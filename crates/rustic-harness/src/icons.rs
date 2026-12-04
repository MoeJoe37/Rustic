//! The strip's icons (HAR-03): vector paths on a 16-unit grid, drawn as
//! 1.5-unit round strokes in a role colour, so they scale with the UI
//! scale and recolour with the theme. No icon font, no bitmaps.
//!
//! Each icon has a label, used as its accessible name and tooltip, and
//! says whether a right-to-left interface mirrors it (direction arrows do;
//! reload, close and the rest do not).

/// The size of the grid every path is drawn on.
pub const GRID: u32 = 16;

/// An icon of the trusted strip.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Icon {
    /// Go back.
    Back,
    /// Go forward.
    Forward,
    /// Reload the page.
    Reload,
    /// Stop loading.
    Stop,
    /// Close a tab, a bar or a notice.
    Close,
    /// Open a new tab.
    NewTab,
    /// Shields (blocking for this site).
    Shields,
    /// Extensions.
    Extensions,
    /// Downloads.
    Downloads,
    /// The browser menu.
    Menu,
    /// Bookmark this page.
    Bookmark,
    /// Find in page.
    Find,
    /// The previous find match.
    Previous,
    /// The next find match.
    Next,
    /// Zoom in.
    ZoomIn,
    /// Zoom out.
    ZoomOut,
    /// Site information and permissions.
    SiteInfo,
}

impl Icon {
    /// Every icon.
    pub const ALL: [Self; 17] = [
        Self::Back,
        Self::Forward,
        Self::Reload,
        Self::Stop,
        Self::Close,
        Self::NewTab,
        Self::Shields,
        Self::Extensions,
        Self::Downloads,
        Self::Menu,
        Self::Bookmark,
        Self::Find,
        Self::Previous,
        Self::Next,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::SiteInfo,
    ];

    /// The SVG path data, on a [`GRID`]-unit square, for a stroke.
    pub const fn path(self) -> &'static str {
        match self {
            Self::Back => "M13 8H3.5M7.5 3.5L3 8l4.5 4.5",
            Self::Forward => "M3 8h9.5M8.5 3.5L13 8l-4.5 4.5",
            Self::Reload => "M13 8a5 5 0 1 1-1.5-3.6M13 2.5v3.5h-3.5",
            Self::Stop | Self::Close => "M4 4l8 8M12 4l-8 8",
            Self::NewTab | Self::ZoomIn => "M8 3v10M3 8h10",
            Self::ZoomOut => "M3 8h10",
            Self::Shields => "M8 1.8l5 2v4c0 3-2.2 5.2-5 6.4-2.8-1.2-5-3.4-5-6.4v-4z",
            Self::Extensions => "M3 6h3V4.5a1.5 1.5 0 0 1 3 0V6h3v3h-1.5a1.5 1.5 0 0 0 0 3H12v2H3z",
            Self::Downloads => "M8 2.5v8M4.5 7L8 10.5 11.5 7M3 13.5h10",
            Self::Menu => "M3 4h10M3 8h10M3 12h10",
            Self::Bookmark => "M4 2.5h8v11L8 10.5l-4 3z",
            Self::Find => "M7 2.5a4.5 4.5 0 1 1 0 9 4.5 4.5 0 0 1 0-9zM10.3 10.3L13.5 13.5",
            Self::Previous => "M3.5 10L8 5.5l4.5 4.5",
            Self::Next => "M3.5 6L8 10.5 12.5 6",
            Self::SiteInfo => "M8 2.5a5.5 5.5 0 1 1 0 11 5.5 5.5 0 0 1 0-11zM8 7.5v3.5M8 5.2v.1",
        }
    }

    /// The accessible name and tooltip, in sentence case.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Back => "Back",
            Self::Forward => "Forward",
            Self::Reload => "Reload",
            Self::Stop => "Stop loading",
            Self::Close => "Close",
            Self::NewTab => "New tab",
            Self::Shields => "Shields",
            Self::Extensions => "Extensions",
            Self::Downloads => "Downloads",
            Self::Menu => "Menu",
            Self::Bookmark => "Bookmark this page",
            Self::Find => "Find in page",
            Self::Previous => "Previous match",
            Self::Next => "Next match",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::SiteInfo => "Site information",
        }
    }

    /// Whether a right-to-left interface mirrors the icon: arrows that
    /// mean "earlier" and "later" point the other way there.
    pub const fn mirrors(self) -> bool {
        matches!(self, Self::Back | Self::Forward)
    }

    /// The icon as an SVG element `size` CSS pixels square in `color`
    /// (a `#RRGGBB` string), mirrored when `rtl` and [`Icon::mirrors`].
    pub fn svg(self, size: u32, color: &str, rtl: bool) -> String {
        let flip = if rtl && self.mirrors() {
            " transform=\"translate(16 0) scale(-1 1)\""
        } else {
            ""
        };
        format!(
            "<svg width=\"{size}\" height=\"{size}\" viewBox=\"0 0 {GRID} {GRID}\" \
             aria-hidden=\"true\"><path d=\"{}\"{flip} fill=\"none\" stroke=\"{color}\" \
             stroke-width=\"1.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/></svg>",
            self.path()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The absolute coordinates a path visits, following relative moves.
    fn points(path: &str) -> Vec<(f64, f64)> {
        let mut out = Vec::new();
        let mut numbers = Vec::new();
        let mut command = ' ';
        let mut number = String::new();
        let (mut x, mut y) = (0.0, 0.0);
        let flush = |number: &mut String, numbers: &mut Vec<f64>| {
            if !number.is_empty() {
                numbers.push(number.parse::<f64>().expect("a number"));
                number.clear();
            }
        };
        let mut apply = |command: char, numbers: &mut Vec<f64>, x: &mut f64, y: &mut f64| {
            let relative = command.is_ascii_lowercase();
            let step = match command.to_ascii_uppercase() {
                'M' | 'L' => 2,
                'H' | 'V' => 1,
                'A' => 7,
                'C' => 6,
                _ => 0,
            };
            if step == 0 {
                numbers.clear();
                return;
            }
            for chunk in numbers.chunks(step) {
                if chunk.len() < step {
                    break;
                }
                let (dx, dy) = match command.to_ascii_uppercase() {
                    'H' => (chunk[0], if relative { 0.0 } else { *y }),
                    'V' => (if relative { 0.0 } else { *x }, chunk[0]),
                    _ => (chunk[step - 2], chunk[step - 1]),
                };
                if relative {
                    *x += dx;
                    *y += dy;
                } else {
                    *x = dx;
                    *y = dy;
                }
                out.push((*x, *y));
            }
            numbers.clear();
        };
        for c in path.chars() {
            if c.is_ascii_alphabetic() {
                flush(&mut number, &mut numbers);
                apply(command, &mut numbers, &mut x, &mut y);
                command = c;
            } else if c == '-' {
                flush(&mut number, &mut numbers);
                number.push(c);
            } else if c == ' ' || c == ',' {
                flush(&mut number, &mut numbers);
            } else if c == '.' && number.contains('.') {
                flush(&mut number, &mut numbers);
                number.push('0');
                number.push(c);
            } else {
                number.push(c);
            }
        }
        flush(&mut number, &mut numbers);
        apply(command, &mut numbers, &mut x, &mut y);
        out
    }

    #[test]
    fn every_icon_stays_inside_its_grid_with_room_for_the_stroke() {
        for icon in Icon::ALL {
            let points = points(icon.path());
            assert!(points.len() >= 2, "{icon:?}");
            for (x, y) in points {
                assert!(
                    (1.0..=15.0).contains(&x) && (1.0..=15.0).contains(&y),
                    "{icon:?} visits {x},{y}"
                );
            }
        }
    }

    #[test]
    fn labels_are_unique_sentence_case_names() {
        let mut seen = std::collections::HashSet::new();
        for icon in Icon::ALL {
            let label = icon.label();
            assert!(seen.insert(label), "{label}");
            let mut chars = label.chars();
            assert!(chars.next().is_some_and(char::is_uppercase), "{label}");
            assert!(chars.all(|c| !c.is_uppercase()), "{label}");
        }
    }

    #[test]
    fn only_direction_arrows_mirror_in_right_to_left() {
        let mirrored: Vec<_> = Icon::ALL.into_iter().filter(|i| i.mirrors()).collect();
        assert_eq!(mirrored, [Icon::Back, Icon::Forward]);
        assert!(Icon::Back.svg(16, "#000000", true).contains("scale(-1 1)"));
        assert!(!Icon::Reload.svg(16, "#000000", true).contains("scale"));
    }
}
