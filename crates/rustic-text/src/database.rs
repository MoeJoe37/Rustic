//! A set of loaded faces and CSS font matching (CSS Fonts 4 §5.2).

use crate::error::FontError;
use crate::face::{Face, FaceStyle, FontLimits};
use crate::fallback::{FallbackScript, FontPlatform, system_fallback_families};

/// One entry of a CSS `font-family` list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FamilyRef<'a> {
    /// A named family, matched ASCII case-insensitively.
    Named(&'a str),
    /// A generic family keyword such as `serif` or `monospace`.
    Generic(&'a str),
}

/// The style descriptors a face is matched against.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceQuery {
    /// Desired weight (`font-weight`, 1–1000).
    pub weight: f64,
    /// Desired slope.
    pub style: FaceStyle,
    /// Desired width (`font-stretch` percentage).
    pub stretch: f64,
}

impl Default for FaceQuery {
    fn default() -> Self {
        Self {
            weight: 400.0,
            style: FaceStyle::Normal,
            stretch: 100.0,
        }
    }
}

/// Loaded faces plus generic-family and last-resort mappings.
///
/// The embedder loads faces explicitly or grants roots to the bounded
/// discovery API. Native font services remain platform work (TD-85).
#[derive(Clone, Debug, Default)]
pub struct FontDatabase {
    faces: Vec<Face>,
    generics: Vec<(String, String)>,
    fallback: Option<String>,
    palettes: Vec<PaletteValues>,
}

/// The palette a `@font-palette-values` rule starts from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BasePalette {
    /// The first palette flagged for light backgrounds.
    Light,
    /// The first palette flagged for dark backgrounds.
    Dark,
    /// The palette at this index (the default one when out of range).
    Index(u16),
}

/// A `@font-palette-values` rule (CSS Fonts 4 §8.2): a named palette for
/// the faces of some families.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaletteValues {
    /// The rule's dashed ident.
    pub name: String,
    /// The families it applies to.
    pub families: Vec<String>,
    /// The palette it starts from (`None`: the default one).
    pub base: Option<BasePalette>,
    /// Entries replaced by index, in order (the last wins).
    pub overrides: Vec<(u16, crate::color::Rgba)>,
}

impl PaletteValues {
    /// This palette's colors for `face`: the base palette with the
    /// overrides applied (indexes outside the palette are ignored).
    pub fn colors(&self, face: &Face) -> Vec<crate::color::Rgba> {
        let palettes = face.palettes();
        let flagged = |light: bool| {
            palettes
                .iter()
                .position(|p| if light { p.light } else { p.dark })
                .unwrap_or(0)
        };
        let index = match self.base {
            None => 0,
            Some(BasePalette::Light) => flagged(true),
            Some(BasePalette::Dark) => flagged(false),
            Some(BasePalette::Index(i)) => usize::from(i),
        };
        let mut colors = palettes
            .get(index)
            .or(palettes.first())
            .map(|p| p.colors.clone())
            .unwrap_or_default();
        for &(i, color) in &self.overrides {
            if let Some(slot) = colors.get_mut(usize::from(i)) {
                *slot = color;
            }
        }
        colors
    }
}

impl FontDatabase {
    /// Whether `other` holds the same faces in the same order, with the
    /// same generic families and fallback: layouts made with either agree
    /// (incremental relayout keeps a layout across databases this way).
    pub fn same_faces_as(&self, other: &Self) -> bool {
        self.generics == other.generics
            && self.fallback == other.fallback
            && self.palettes == other.palettes
            && self.faces.len() == other.faces.len()
            && self
                .faces
                .iter()
                .zip(&other.faces)
                .all(|(a, b)| a.same_as(b))
    }

    /// An empty database.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse and add a font, returning its index.
    pub fn load(&mut self, data: Vec<u8>, limits: &FontLimits) -> Result<usize, FontError> {
        let face = Face::parse(data, limits)?;
        self.faces.push(face);
        Ok(self.faces.len() - 1)
    }

    /// Parse and add every face of a font or an OpenType collection
    /// (each collection member is extracted with
    /// [`crate::collection_face`]), returning their indexes. Nothing is
    /// added unless every face parses.
    pub fn load_all(
        &mut self,
        data: Vec<u8>,
        limits: &FontLimits,
    ) -> Result<Vec<usize>, FontError> {
        let Some(count) = crate::collection_len(&data) else {
            return self.load(data, limits).map(|index| vec![index]);
        };
        let mut faces = Vec::with_capacity(count.min(64));
        for index in 0..count {
            let member = crate::collection_face(&data, index, limits)?;
            faces.push(Face::parse(member, limits)?);
        }
        let first = self.faces.len();
        self.faces.extend(faces);
        Ok((first..self.faces.len()).collect())
    }

    /// Add a face from an `@font-face` rule (see [`Face::with_descriptors`]).
    /// Web faces hide installed faces of the same family name, and among
    /// web faces that match a request equally the one added first wins, so
    /// add them latest rule first (CSS Fonts 4 §4.1).
    pub fn add_web_face(&mut self, face: Face) -> usize {
        self.faces.push(face);
        self.faces.len() - 1
    }

    pub(crate) fn append_faces(&mut self, faces: Vec<Face>) {
        self.faces.extend(faces);
    }

    /// Every face, in load order.
    pub fn faces(&self) -> &[Face] {
        &self.faces
    }

    /// Map a generic family keyword (for example `sans-serif`) to a family.
    pub fn set_generic_family(&mut self, generic: &str, family: &str) {
        self.generics
            .retain(|(g, _)| !g.eq_ignore_ascii_case(generic));
        self.generics.push((generic.to_owned(), family.to_owned()));
    }

    /// Replace the `@font-palette-values` rules, in cascade order.
    pub fn set_palette_values(&mut self, palettes: Vec<PaletteValues>) {
        self.palettes = palettes;
    }

    /// The `@font-palette-values` rule named `name` for a face of
    /// `family`: the last such rule wins (CSS Fonts 4 §8.2).
    pub fn palette_values(&self, name: &str, family: &str) -> Option<&PaletteValues> {
        self.palettes
            .iter()
            .rev()
            .find(|p| p.name == name && p.families.iter().any(|f| f.eq_ignore_ascii_case(family)))
    }

    /// The family used when no `font-family` entry matches any face.
    pub fn set_fallback_family(&mut self, family: &str) {
        self.fallback = Some(family.to_owned());
    }

    pub(crate) fn generic_family(&self, generic: &str) -> Option<&str> {
        self.generics
            .iter()
            .find(|(g, _)| g.eq_ignore_ascii_case(generic))
            .map(|(_, family)| family.as_str())
    }

    pub(crate) fn fallback_family(&self) -> Option<&str> {
        self.fallback.as_deref()
    }

    /// The faces of `family`: its web faces if it has any, else its
    /// installed faces.
    pub(crate) fn family_faces(&self, family: &str) -> Vec<&Face> {
        let faces: Vec<&Face> = self
            .faces
            .iter()
            .filter(|face| {
                face.families()
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(family))
            })
            .collect();
        if faces.iter().any(|f| f.is_web()) {
            faces.into_iter().filter(|f| f.is_web()).collect()
        } else {
            faces
        }
    }

    /// The faces to use for `family`: its best face, and for a web family
    /// every other web face with the same descriptors (a family split by
    /// `unicode-range` acts as one composite face, CSS Fonts 4 §4.5).
    pub(crate) fn family_chain(&self, family: &str, query: &FaceQuery) -> Vec<&Face> {
        let faces = self.family_faces(family);
        let Some(best) = best_face(faces.iter().copied(), query) else {
            return Vec::new();
        };
        if !best.is_web() {
            return vec![best];
        }
        let key = |f: &Face| {
            (
                f.stretch_toward(query.stretch),
                f.style(),
                f.weight_toward(query.weight),
            )
        };
        let wanted = key(best);
        faces.into_iter().filter(|f| key(f) == wanted).collect()
    }

    /// The face CSS would use as the *first available font* for this family
    /// list and style: the first family with any face, then the best face of
    /// it by stretch, style and weight. Falls back to the fallback family.
    pub fn select<'a>(
        &self,
        families: impl IntoIterator<Item = FamilyRef<'a>>,
        query: &FaceQuery,
    ) -> Option<&Face> {
        for family in families {
            let name = match family {
                FamilyRef::Named(name) => name,
                FamilyRef::Generic(generic) => match self
                    .generics
                    .iter()
                    .find(|(g, _)| g.eq_ignore_ascii_case(generic))
                {
                    Some((_, family)) => family.as_str(),
                    None => continue,
                },
            };
            // CSS Fonts 4 §5.2: the first available font is the first font in
            // the family list whose unicode-range includes U+0020 (space).
            let faces = self.family_faces(name);
            let space_faces: Vec<&Face> = faces
                .into_iter()
                .filter(|f| f.covers_unicode(' '))
                .collect();
            if let Some(face) = best_face(space_faces, query) {
                return Some(face);
            }
        }
        let fallback = self.fallback.as_deref()?;
        best_face(self.family_faces(fallback), query)
    }

    pub(crate) fn face_index(&self, face: &Face) -> Option<usize> {
        self.faces.iter().position(|f| std::ptr::eq(f, face))
    }

    /// Best installed (non-web) face of `family` that satisfies `covers`.
    fn best_covering_installed_in_family<F>(
        &self,
        family: &str,
        query: &FaceQuery,
        covers: &F,
    ) -> Option<usize>
    where
        F: Fn(&Face) -> bool,
    {
        let candidates: Vec<&Face> = self
            .faces
            .iter()
            .filter(|face| {
                !face.is_web()
                    && face
                        .families()
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(family))
                    && covers(face)
            })
            .collect();
        let best = best_face(candidates, query)?;
        self.face_index(best)
    }

    /// Resolve a fallback face for `c` using the current OS's per-script
    /// fallback family table, then the configured fallback family, then any
    /// loaded installed face whose `cmap` maps `c` to a non-zero glyph.
    pub fn resolve_fallback_for_char(&self, c: char, query: &FaceQuery) -> Option<usize> {
        self.resolve_fallback_for_char_on(c, query, FontPlatform::current())
    }

    /// Resolve a fallback face for `c` on an explicit [`FontPlatform`]: walk
    /// [`system_fallback_families`] for `FallbackScript::for_char(c)`, then
    /// the database's fallback family, then any installed face whose `cmap`
    /// maps `c` to a non-zero glyph (`glyph_id != 0`).
    pub fn resolve_fallback_for_char_on(
        &self,
        c: char,
        query: &FaceQuery,
        platform: FontPlatform,
    ) -> Option<usize> {
        let script = FallbackScript::for_char(c);
        let covers = |face: &Face| face.glyph_index(c).is_some();
        for &family in system_fallback_families(platform, script) {
            if let Some(index) = self.best_covering_installed_in_family(family, query, &covers) {
                return Some(index);
            }
        }
        if let Some(fallback) = self.fallback.as_deref() {
            if let Some(index) = self.best_covering_installed_in_family(fallback, query, &covers) {
                return Some(index);
            }
        }
        for (index, face) in self.faces.iter().enumerate() {
            if face.is_web() || !covers(face) {
                continue;
            }
            if let Some(best) =
                self.best_covering_installed_in_family(face.family(), query, &covers)
            {
                return Some(best);
            }
            return Some(index);
        }
        None
    }

    /// Select the best face index in `self` for one grapheme `cluster`,
    /// preferring the primary requested face and web faces in `chain`, then
    /// the current OS's script-specific fallback chain, then the remaining
    /// faces of `chain`, then any installed face in `self` with non-zero
    /// `cmap` coverage before falling back to `chain`'s first face.
    pub fn select_face_for_cluster(
        &self,
        chain: &[usize],
        cluster: &[char],
        rtl: bool,
        query: &FaceQuery,
    ) -> Option<usize> {
        self.select_face_for_cluster_on(chain, cluster, rtl, query, FontPlatform::current())
    }

    /// Select the best face index in `self` for one grapheme `cluster` using
    /// `platform`'s per-script system font fallback table.
    pub fn select_face_for_cluster_on(
        &self,
        chain: &[usize],
        cluster: &[char],
        rtl: bool,
        query: &FaceQuery,
        platform: FontPlatform,
    ) -> Option<usize> {
        let valid_chain: Vec<(usize, &Face)> = chain
            .iter()
            .filter_map(|&i| self.faces.get(i).map(|f| (i, f)))
            .collect();
        let visible: Vec<char> = cluster
            .iter()
            .copied()
            .filter(|&c| !crate::shape::is_invisible(c))
            .collect();
        if visible.is_empty() {
            return valid_chain.first().map(|&(i, _)| i);
        }
        let &(primary_idx, primary_face) = valid_chain.first()?;
        let script = FallbackScript::for_cluster(&visible);
        let mapped = |f: &Face, c: char| {
            f.glyph_index(c).is_some()
                || (rtl && crate::unicode::mirrored(c).is_some_and(|m| f.glyph_index(m).is_some()))
        };

        let pick_matching = |covers: &dyn Fn(&Face) -> bool| -> Option<usize> {
            // 1. Primary face from the requested chain.
            if covers(primary_face) {
                return Some(primary_idx);
            }
            // 2. Explicitly requested web faces (e.g. unicode-range-split
            //    `@font-face` composites).
            for &(idx, face) in &valid_chain[1..] {
                if face.is_web() && covers(face) {
                    return Some(idx);
                }
            }
            // 3. OS script-specific system fallback families in priority order.
            for &family in system_fallback_families(platform, script) {
                if let Some(index) = self.best_covering_installed_in_family(family, query, &covers)
                {
                    return Some(index);
                }
            }
            // 4. Remaining faces from the caller's chain, in order.
            for &(idx, face) in &valid_chain[1..] {
                if !face.is_web() && covers(face) {
                    return Some(idx);
                }
            }
            // 5. Configured fallback family and any remaining installed face
            //    so characters never emit `.notdef` while any loaded face
            //    covers them.
            if let Some(fallback) = self.fallback.as_deref() {
                if let Some(index) =
                    self.best_covering_installed_in_family(fallback, query, &covers)
                {
                    return Some(index);
                }
            }
            for (index, face) in self.faces.iter().enumerate() {
                if face.is_web() || !covers(face) {
                    continue;
                }
                if let Some(best) =
                    self.best_covering_installed_in_family(face.family(), query, &covers)
                {
                    return Some(best);
                }
                return Some(index);
            }
            None
        };

        let covers_all = |f: &Face| visible.iter().all(|&c| mapped(f, c));
        let covers_first = |f: &Face| visible.first().is_some_and(|&c| mapped(f, c));

        pick_matching(&covers_all)
            .or_else(|| pick_matching(&covers_first))
            .or(Some(primary_idx))
    }
}

/// CSS Fonts 4 §5.2 step 4: narrow by `font-stretch`, then `font-style`,
/// then `font-weight`. A web face's ranges offer the value nearest the
/// request. Equal candidates keep load order.
pub fn best_face<'f>(
    faces: impl IntoIterator<Item = &'f Face>,
    query: &FaceQuery,
) -> Option<&'f Face> {
    let candidates: Vec<&Face> = faces.into_iter().collect();
    let stretches: Vec<f64> = candidates
        .iter()
        .map(|f| f.stretch_toward(query.stretch))
        .collect();
    let stretch = nearest(&stretches, query.stretch, 100.0, 100.0)?;
    let candidates: Vec<&Face> = candidates
        .into_iter()
        .filter(|f| f.stretch_toward(query.stretch) == stretch)
        .collect();
    let order: [FaceStyle; 3] = match query.style {
        FaceStyle::Italic => [FaceStyle::Italic, FaceStyle::Oblique, FaceStyle::Normal],
        FaceStyle::Oblique => [FaceStyle::Oblique, FaceStyle::Italic, FaceStyle::Normal],
        FaceStyle::Normal => [FaceStyle::Normal, FaceStyle::Oblique, FaceStyle::Italic],
    };
    let style = order
        .into_iter()
        .find(|s| candidates.iter().any(|f| f.style() == *s))?;
    let candidates: Vec<&Face> = candidates
        .into_iter()
        .filter(|f| f.style() == style)
        .collect();
    let weights: Vec<f64> = candidates
        .iter()
        .map(|f| f.weight_toward(query.weight))
        .collect();
    let weight = nearest(&weights, query.weight, 400.0, 500.0)?;
    candidates
        .into_iter()
        .find(|f| f.weight_toward(query.weight) == weight)
}

/// The shared shape of the stretch and weight rules. With `desired` inside
/// `[low, high]`, values from `desired` up to `high` are tried ascending,
/// then values below `desired` descending, then values above `high`
/// ascending. Below `low`, lower values (descending) come first, then
/// higher (ascending); above `high`, higher first, then lower. For stretch
/// `low == high == 100`; for weight `400..=500`.
fn nearest(values: &[f64], desired: f64, low: f64, high: f64) -> Option<f64> {
    if values.contains(&desired) {
        return Some(desired);
    }
    let max_below = |limit: f64| {
        values
            .iter()
            .copied()
            .filter(|&v| v < limit)
            .reduce(f64::max)
    };
    let min_above = |limit: f64| {
        values
            .iter()
            .copied()
            .filter(|&v| v > limit)
            .reduce(f64::min)
    };
    if desired >= low && desired <= high {
        values
            .iter()
            .copied()
            .filter(|&v| v > desired && v <= high)
            .reduce(f64::min)
            .or_else(|| max_below(desired))
            .or_else(|| min_above(high))
    } else if desired < low {
        max_below(desired).or_else(|| min_above(desired))
    } else {
        min_above(desired).or_else(|| max_below(desired))
    }
}

#[cfg(test)]
mod tests {
    use super::nearest;

    #[test]
    fn weight_rules_follow_css_fonts_4() {
        let w = [100.0, 300.0, 600.0, 900.0];
        assert_eq!(nearest(&w, 400.0, 400.0, 500.0), Some(300.0));
        assert_eq!(
            nearest(&[300.0, 450.0, 600.0], 400.0, 400.0, 500.0),
            Some(450.0)
        );
        assert_eq!(nearest(&[300.0, 600.0], 500.0, 400.0, 500.0), Some(300.0));
        assert_eq!(nearest(&[600.0, 800.0], 450.0, 400.0, 500.0), Some(600.0));
        assert_eq!(nearest(&w, 200.0, 400.0, 500.0), Some(100.0));
        assert_eq!(nearest(&[300.0, 600.0], 200.0, 400.0, 500.0), Some(300.0));
        assert_eq!(nearest(&w, 700.0, 400.0, 500.0), Some(900.0));
        assert_eq!(nearest(&[300.0, 600.0], 700.0, 400.0, 500.0), Some(600.0));
        assert_eq!(nearest(&[], 400.0, 400.0, 500.0), None);
    }

    #[test]
    fn stretch_rules_follow_css_fonts_4() {
        let s = [62.5, 75.0, 125.0];
        // Condensed requests prefer narrower, then wider.
        assert_eq!(nearest(&s, 87.5, 100.0, 100.0), Some(75.0));
        assert_eq!(nearest(&[125.0, 150.0], 87.5, 100.0, 100.0), Some(125.0));
        // 100% counts as "at or below normal": narrower first.
        assert_eq!(nearest(&s, 100.0, 100.0, 100.0), Some(75.0));
        // Expanded requests prefer wider, then narrower.
        assert_eq!(nearest(&s, 112.5, 100.0, 100.0), Some(125.0));
        assert_eq!(nearest(&[62.5, 75.0], 150.0, 100.0, 100.0), Some(75.0));
    }
}
