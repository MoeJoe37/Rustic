//! The pinned upstream feature and license inventory (BLK-01).
//!
//! Rustic Block follows uBlock Origin's documented filter syntax and
//! behavior at one pinned release. This table is the supported-feature
//! matrix: every upstream capability is listed as ported, partly ported
//! (with the gap) or not ported (with its technical-debt entry), so a
//! missing host API never silently drops a feature. Update it, and the
//! pin, when the port follows a newer upstream release.

/// The upstream release the port follows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Upstream {
    /// Project.
    pub project: &'static str,
    /// Release tag.
    pub tag: &'static str,
    /// Commit of the tag.
    pub commit: &'static str,
    /// Its license (Rustic Block copies no upstream code, lists or
    /// resources; any future import must keep this license's notices).
    pub license: &'static str,
    /// Where it lives.
    pub repository: &'static str,
}

/// The pin.
pub const UPSTREAM: Upstream = Upstream {
    project: "uBlock Origin",
    tag: "1.77.4",
    commit: "107ff911f2c091fb38ef9b3d3c7e84e2d0eb18fa",
    license: "GPL-3.0-or-later",
    repository: "https://github.com/gorhill/uBlock",
};

/// How much of a capability is ported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    /// Implemented and tested.
    Ported,
    /// Implemented with a recorded gap.
    Partial(&'static str),
    /// Not implemented; filters that need it are refused, never applied
    /// half-way.
    NotPorted(&'static str),
}

/// One row of the matrix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Feature {
    /// Area.
    pub area: &'static str,
    /// Capability.
    pub name: &'static str,
    /// Status.
    pub status: Status,
}

const fn row(area: &'static str, name: &'static str, status: Status) -> Feature {
    Feature { area, name, status }
}

use Status::{NotPorted, Partial, Ported};

/// The matrix.
pub const FEATURES: &[Feature] = &[
    row(
        "static network",
        "plain, `||` hostname, `|` anchors, `*`, `^` patterns",
        Ported,
    ),
    row(
        "static network",
        "regular-expression patterns (bounded matcher)",
        Ported,
    ),
    row("static network", "`@@` exceptions and `important`", Ported),
    row(
        "static network",
        "request types (`script`, `image`, `xhr`, `frame`, `popup`, …) and `~type`",
        Ported,
    ),
    row("static network", "`1p`/`3p`/`strict1p`/`strict3p`", Ported),
    row(
        "static network",
        "`domain=`/`from=`, `to=`, `denyallow=`, entity `name.*`",
        Ported,
    ),
    row(
        "static network",
        "`badfilter`, `match-case`, `method=`",
        Ported,
    ),
    row(
        "static network",
        "`redirect=`/`redirect-rule=` with priorities and exceptions",
        Ported,
    ),
    row(
        "static network",
        "`removeparam=` (names, `~`, regular expressions)",
        Ported,
    ),
    row("static network", "`csp=` and `@@…$csp`", Ported),
    row(
        "static network",
        "`header=` response-header blocking",
        Ported,
    ),
    row(
        "static network",
        "`$document` page exceptions, `genericblock`, `elemhide`, `generichide`, `specifichide`",
        Ported,
    ),
    row(
        "static network",
        "strict-blocking warning page for blocked documents",
        Partial(
            "navigation is cancelled; the trusted warning page with a proceed button is TD-239",
        ),
    ),
    row(
        "static network",
        "`media` and `ping` types",
        Partial("the broker has no media or ping destinations yet (TD-236)"),
    ),
    row("static network", "`websocket` type", Ported),
    row(
        "static network",
        "`cname` uncloaking, `ipaddress=`",
        NotPorted("TD-237"),
    ),
    row(
        "static network",
        "`permissions=`, `replace=`, `urlskip=`, `uritransform=`",
        NotPorted("TD-237"),
    ),
    row(
        "cosmetic",
        "generic and specific element hiding, `#@#` exceptions",
        Ported,
    ),
    row(
        "cosmetic",
        "procedural: `has-text`, `matches-attr`, `matches-css*`, `matches-media`, `matches-path`, `min-text-length`, `upward`, `has`/`if`, `not`/`if-not`, `others`, `watch-attr`, `spath`",
        Ported,
    ),
    row(
        "cosmetic",
        "actions: `:style()`, `:remove()`, `:remove-attr()`, `:remove-class()`",
        Ported,
    ),
    row("cosmetic", "`:xpath()`, `:shadow()`", NotPorted("TD-238")),
    row(
        "cosmetic",
        "hiding through a user style sheet (invisible to the page)",
        Partial("hiding uses a world-inserted `<style>` and style attributes (TD-238)"),
    ),
    row(
        "scriptlets",
        "set-constant, abort-on-property-read/write, no-setTimeout-if, no-setInterval-if, addEventListener-defuser, remove-attr, remove-class, nowebrtc, json-prune, noeval-if, no-fetch-if, no-xhr-if, no-window-open-if",
        Ported,
    ),
    row(
        "scriptlets",
        "the remaining upstream scriptlets (abort-current-script, trusted-* and others)",
        NotPorted("TD-240"),
    ),
    row(
        "resources",
        "1x1.gif, noop.js, noop.css, noop.html/noopframe, noop.txt, noop.json, empty",
        Ported,
    ),
    row(
        "resources",
        "media and script surrogates (noopmp4-1s, google-analytics shims, …)",
        NotPorted("TD-240; filters naming them block instead"),
    ),
    row(
        "html filtering",
        "`##^` HTML filters",
        Partial(
            "applied in the isolated world at document start, not on the response stream (TD-245)",
        ),
    ),
    row(
        "html filtering",
        "`##^responseheader()` for location, refresh, report-to",
        Ported,
    ),
    row(
        "dynamic",
        "host and type rules (`*`, image, 3p, inline-script, 1p-script, 3p-script, 3p-frame), noop",
        Ported,
    ),
    row("dynamic", "URL rules", Ported),
    row(
        "dynamic",
        "switches: no-popups, no-large-media, no-cosmetic-filtering, no-remote-fonts, no-scripting, no-csp-reports",
        Ported,
    ),
    row("dynamic", "trusted sites", Ported),
    row(
        "lists",
        "metadata, `!#if`/`!#else`/`!#endif`, `!#include`",
        Ported,
    ),
    row(
        "lists",
        "authenticated updates, budgets, transactional publish, rollback",
        Ported,
    ),
    row(
        "ui",
        "popup model, dashboard, my filters, my rules, trusted sites, backup and restore, logger, element picker and zapper",
        Partial("models and a trusted HTML rendering; native shell panels are TD-241"),
    ),
];

/// The rows with a status other than [`Status::Ported`].
pub fn gaps() -> impl Iterator<Item = &'static Feature> {
    FEATURES.iter().filter(|feature| feature.status != Ported)
}
