//! Loading-pipeline request priorities and scheduling (PERF-09, ADR 0118).
//!
//! A document's subresource requests carry an RFC 9218 priority: an
//! urgency from 0 (most urgent) to 7 and an incremental flag. The
//! priority is derived from the request's [`LoadRole`] (what the
//! request does for the page: blocks rendering, blocks the parser, fills
//! an image in or out of the viewport, speculates a later navigation) and
//! the author's Fetch priority hint (`fetchpriority` attribute or the
//! `priority` member of `RequestInit`, [`FetchPriority`]).
//!
//! The priority is sent as the `Priority` header field (RFC 9218 §5),
//! which carries the same signal over HTTP/1.1, HTTP/2 and HTTP/3, and it
//! orders the client's own [`LoadScheduler`]: requests waiting for a slot
//! start most urgent first, and delayable ones (images and speculative
//! prefetches) are held to a small number while render- or
//! parser-blocking requests are in flight, so they do not compete with
//! the requests the first render waits for.
//!
//! Priorities are hints. A renderer may claim any priority for its own
//! document's requests; the scheduler only orders requests of one
//! document, and every request still passes the same policy checks.

use crate::{FetchPriority, Headers, HttpPriority, format_priority_header};

/// The name of the RFC 9218 header field.
pub const PRIORITY_HEADER: &str = "priority";

/// What a request does for the page that makes it, which decides its
/// default urgency.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LoadRole {
    /// A top-level or frame navigation.
    Navigation,
    /// A stylesheet that blocks rendering (`<link rel=stylesheet>` whose
    /// media matches, or `rel=preload as=style`).
    RenderBlockingStyle,
    /// A stylesheet that does not block rendering (non-matching media).
    NonBlockingStyle,
    /// A classic script that blocks the parser.
    ParserBlockingScript,
    /// A deferred or module script (runs after parsing).
    DeferredScript,
    /// An `async` script.
    AsyncScript,
    /// A font (`@font-face` or `rel=preload as=font`).
    Font,
    /// An image expected inside the initial viewport.
    ImageInViewport,
    /// An image outside the viewport, or with unknown position.
    Image,
    /// A script `fetch()` or `rel=preload as=fetch`.
    Fetch,
    /// A speculative navigation prefetch (speculation rules); idle work.
    SpeculativePrefetch,
}

impl LoadRole {
    /// The default urgency and incremental flag for the role.
    fn base(self) -> (u8, bool) {
        match self {
            Self::Navigation => (0, true),
            Self::RenderBlockingStyle => (0, false),
            Self::ParserBlockingScript | Self::Font => (1, false),
            Self::DeferredScript => (2, false),
            Self::AsyncScript | Self::Fetch => (3, false),
            Self::ImageInViewport => (3, true),
            Self::NonBlockingStyle => (4, false),
            Self::Image => (5, true),
            Self::SpeculativePrefetch => (7, true),
        }
    }
}

/// The RFC 9218 priority of a request with `role` and the author's hint:
/// `high` makes it one step more urgent, `low` one step less (never past
/// the ends of the scale), `auto` keeps the role's default. A speculative
/// prefetch stays at the lowest urgency whatever the hint.
pub fn request_priority(role: LoadRole, hint: FetchPriority) -> HttpPriority {
    let (urgency, incremental) = role.base();
    let urgency = match (role, hint) {
        (LoadRole::SpeculativePrefetch, _) | (_, FetchPriority::Auto) => urgency,
        (_, FetchPriority::High) => urgency.saturating_sub(1),
        (_, FetchPriority::Low) => urgency.saturating_add(1),
    };
    HttpPriority::new(urgency, incremental)
}

/// Set the `Priority` header of `headers` to `priority`, replacing any
/// value already there.
pub fn set_priority_header(headers: &mut Headers, priority: HttpPriority) {
    let value = format_priority_header(priority);
    headers.remove(PRIORITY_HEADER);
    // The formatted value is always a valid field value.
    let _ = headers.append(PRIORITY_HEADER, value.as_bytes());
}

/// The scheduler's bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SchedulerLimits {
    /// Most requests in flight at once.
    pub max_in_flight: usize,
    /// Most delayable requests in flight while a blocking one is.
    pub max_delayable_while_blocked: usize,
    /// Requests at this urgency or less urgent are delayable.
    pub delayable_urgency: u8,
    /// Requests at this urgency or more urgent block delayable ones.
    pub blocking_urgency: u8,
    /// Most requests waiting for a slot; more are refused.
    pub max_queued: usize,
}

impl Default for SchedulerLimits {
    fn default() -> Self {
        Self {
            max_in_flight: 32,
            max_delayable_while_blocked: 2,
            delayable_urgency: 4,
            blocking_urgency: 1,
            max_queued: 256,
        }
    }
}

/// A priority queue of requests waiting to start, in urgency order and
/// first-come within an urgency.
#[derive(Debug)]
pub struct LoadScheduler<T> {
    limits: SchedulerLimits,
    queued: Vec<(HttpPriority, u64, T)>,
    next: u64,
}

impl<T> Default for LoadScheduler<T> {
    fn default() -> Self {
        Self::new(SchedulerLimits::default())
    }
}

impl<T> LoadScheduler<T> {
    /// An empty scheduler with `limits`.
    pub fn new(limits: SchedulerLimits) -> Self {
        Self {
            limits,
            queued: Vec::new(),
            next: 0,
        }
    }

    /// The bounds.
    pub fn limits(&self) -> SchedulerLimits {
        self.limits
    }

    /// Queue `item` at `priority`; a full queue hands it back.
    pub fn push(&mut self, priority: HttpPriority, item: T) -> Result<(), T> {
        if self.queued.len() >= self.limits.max_queued {
            return Err(item);
        }
        let seq = self.next;
        self.next += 1;
        let at = self
            .queued
            .partition_point(|(queued, s, _)| (queued.urgency, *s) <= (priority.urgency, seq));
        self.queued.insert(at, (priority, seq, item));
        Ok(())
    }

    /// Requests waiting.
    pub fn len(&self) -> usize {
        self.queued.len()
    }

    /// Whether nothing waits.
    pub fn is_empty(&self) -> bool {
        self.queued.is_empty()
    }

    /// Take the first waiting request `matches` accepts (a request the
    /// page now needs is started at once, whatever its turn).
    pub fn remove(&mut self, matches: impl Fn(&T) -> bool) -> Option<(HttpPriority, T)> {
        let at = self.queued.iter().position(|(_, _, item)| matches(item))?;
        let (priority, _, item) = self.queued.remove(at);
        Some((priority, item))
    }

    /// Drop every waiting request.
    pub fn clear(&mut self) {
        self.queued.clear();
    }

    /// Whether a request at `urgency` is delayable.
    fn delayable(&self, urgency: u8) -> bool {
        urgency >= self.limits.delayable_urgency
    }

    /// Take the waiting requests that may start now, most urgent first,
    /// given the priorities of the requests already in flight.
    pub fn take_startable(&mut self, in_flight: &[HttpPriority]) -> Vec<(HttpPriority, T)> {
        let mut total = in_flight.len();
        let mut blocking = in_flight
            .iter()
            .any(|p| p.urgency <= self.limits.blocking_urgency);
        let mut delayable = in_flight
            .iter()
            .filter(|p| self.delayable(p.urgency))
            .count();
        let mut started = Vec::new();
        let mut index = 0;
        while index < self.queued.len() && total < self.limits.max_in_flight {
            let urgency = self.queued[index].0.urgency;
            if self.delayable(urgency)
                && blocking
                && delayable >= self.limits.max_delayable_while_blocked
            {
                index += 1;
                continue;
            }
            let (priority, _, item) = self.queued.remove(index);
            total += 1;
            blocking |= urgency <= self.limits.blocking_urgency;
            if self.delayable(urgency) {
                delayable += 1;
            }
            started.push((priority, item));
        }
        started
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_map_to_rfc9218_urgencies_and_hints_shift_them() {
        let p = |role, hint| {
            let p = request_priority(role, hint);
            (p.urgency, p.incremental)
        };
        assert_eq!(p(LoadRole::Navigation, FetchPriority::Auto), (0, true));
        assert_eq!(
            p(LoadRole::RenderBlockingStyle, FetchPriority::Auto),
            (0, false)
        );
        assert_eq!(
            p(LoadRole::RenderBlockingStyle, FetchPriority::High),
            (0, false)
        );
        assert_eq!(
            p(LoadRole::ParserBlockingScript, FetchPriority::Auto),
            (1, false)
        );
        assert_eq!(p(LoadRole::AsyncScript, FetchPriority::Auto), (3, false));
        assert_eq!(p(LoadRole::AsyncScript, FetchPriority::Low), (4, false));
        assert_eq!(p(LoadRole::Image, FetchPriority::Auto), (5, true));
        assert_eq!(p(LoadRole::Image, FetchPriority::High), (4, true));
        assert_eq!(p(LoadRole::ImageInViewport, FetchPriority::High), (2, true));
        assert_eq!(
            p(LoadRole::SpeculativePrefetch, FetchPriority::High),
            (7, true)
        );
        assert_eq!(
            p(LoadRole::SpeculativePrefetch, FetchPriority::Low),
            (7, true)
        );
    }

    #[test]
    fn the_header_is_replaced_not_repeated() {
        let mut headers = Headers::new();
        headers.append("Priority", b"u=6").unwrap();
        set_priority_header(&mut headers, HttpPriority::new(1, false));
        set_priority_header(&mut headers, HttpPriority::new(2, true));
        assert_eq!(headers.get_all("priority").count(), 1);
        assert_eq!(headers.get("priority"), Some(&b"u=2, i"[..]));
    }

    #[test]
    fn waiting_requests_start_most_urgent_first_and_in_arrival_order() {
        let mut scheduler = LoadScheduler::default();
        for (urgency, name) in [(5, "img1"), (0, "css"), (5, "img2"), (1, "js"), (0, "css2")] {
            scheduler
                .push(HttpPriority::new(urgency, false), name)
                .unwrap();
        }
        let started: Vec<_> = scheduler
            .take_startable(&[])
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        // The blocking requests start, then two images while they load.
        assert_eq!(started, ["css", "css2", "js", "img1", "img2"]);
        assert!(scheduler.is_empty());
    }

    #[test]
    fn delayable_requests_wait_while_blocking_ones_are_in_flight() {
        let mut scheduler = LoadScheduler::new(SchedulerLimits {
            max_delayable_while_blocked: 1,
            ..SchedulerLimits::default()
        });
        for name in ["a", "b", "c"] {
            scheduler.push(HttpPriority::new(5, true), name).unwrap();
        }
        scheduler
            .push(HttpPriority::new(3, false), "fetch")
            .unwrap();
        let blocking = [HttpPriority::new(0, false)];
        let first: Vec<_> = scheduler
            .take_startable(&blocking)
            .into_iter()
            .map(|(_, n)| n)
            .collect();
        assert_eq!(first, ["fetch", "a"]);
        // Still blocked, one image in flight: nothing more.
        let in_flight = [HttpPriority::new(0, false), HttpPriority::new(5, true)];
        assert!(scheduler.take_startable(&in_flight).is_empty());
        // The blocking request finished: the rest start.
        let rest: Vec<_> = scheduler
            .take_startable(&[HttpPriority::new(5, true)])
            .into_iter()
            .map(|(_, n)| n)
            .collect();
        assert_eq!(rest, ["b", "c"]);
    }

    #[test]
    fn bounds_hold_and_needed_requests_are_promoted() {
        let mut scheduler = LoadScheduler::new(SchedulerLimits {
            max_in_flight: 2,
            max_queued: 3,
            ..SchedulerLimits::default()
        });
        for name in ["a", "b", "c"] {
            scheduler.push(HttpPriority::new(3, false), name).unwrap();
        }
        assert_eq!(scheduler.push(HttpPriority::new(0, false), "d"), Err("d"));
        assert_eq!(
            scheduler.remove(|name| *name == "c").map(|(_, n)| n),
            Some("c")
        );
        let in_flight = [HttpPriority::new(3, false)];
        assert_eq!(scheduler.take_startable(&in_flight).len(), 1);
        assert_eq!(scheduler.len(), 1);
        scheduler.clear();
        assert!(scheduler.is_empty());
    }
}
