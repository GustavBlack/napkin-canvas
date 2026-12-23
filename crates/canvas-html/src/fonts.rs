//! System and cached font discovery for artboard tooling.
//!
//! System fonts are read from the shared per-thread `parley::FontContext` in
//! [`crate::document`] so inspecting available families never rescans the OS font database.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use parley::fontique::{FamilyId, FontStyle};
use serde::{Deserialize, Serialize};

use crate::document::with_shared_font_context;

/// Standard CSS numeric weight stops sampled from variable-font `wght` axes.
const STANDARD_WEIGHTS: [u16; 9] = [100, 200, 300, 400, 500, 600, 700, 800, 900];

/// Metadata for a font family available to artboards (either installed on the system or cached
/// locally alongside a manifest).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FontFamilyInfo {
    pub family: String,
    pub weights: Vec<u16>,
    pub styles: Vec<String>,
    /// `"system"` or `"cached"`.
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub css_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedFontManifest {
    family: String,
    #[serde(default)]
    weights: Vec<u16>,
    #[serde(default)]
    styles: Option<Vec<String>>,
    #[serde(default)]
    italic: Option<bool>,
    #[serde(default)]
    css_file: Option<String>,
}

/// Lists available font families from the shared system font collection and optional `cached_dir`
/// (`*.json` manifests).
///
/// When `query` is non-empty after trimming, families are filtered by case-insensitive substring
/// match. Results are sorted alphabetically by `family.to_lowercase()`, with `"cached"` entries
/// ordered before `"system"` entries of the same name.
pub fn list_fonts(cached_dir: Option<&Path>, query: Option<&str>) -> Vec<FontFamilyInfo> {
    let query_lower = query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);

    let mut out = collect_system_fonts(query_lower.as_deref());

    if let Some(dir) = cached_dir {
        out.extend(collect_cached_fonts(dir, query_lower.as_deref()));
    }

    out.sort_by(|a, b| {
        a.family
            .to_lowercase()
            .cmp(&b.family.to_lowercase())
            .then_with(|| source_rank(&a.source).cmp(&source_rank(&b.source)))
            .then_with(|| a.family.cmp(&b.family))
    });

    out
}

fn source_rank(source: &str) -> u8 {
    if source == "cached" { 0 } else { 1 }
}

fn collect_system_fonts(query_lower: Option<&str>) -> Vec<FontFamilyInfo> {
    with_shared_font_context(|font_cx| {
        let ids: Vec<FamilyId> = font_cx.collection.family_ids().collect();
        let mut by_name: BTreeMap<String, (BTreeSet<u16>, bool, bool)> = BTreeMap::new();

        for id in ids {
            if let Some(q) = query_lower {
                let matches = font_cx
                    .collection
                    .family_name(id)
                    .is_some_and(|name| name.to_lowercase().contains(q));
                if !matches {
                    continue;
                }
            }

            let Some(family) = font_cx.collection.family(id) else {
                continue;
            };
            let name = family.name().trim();
            // A leading dot marks a face the system keeps for itself (`.SF NS`, `.Al Bayan
            // PUA`): CSS cannot ask for it by that name.
            if name.is_empty() || name.starts_with('.') {
                continue;
            }
            if let Some(q) = query_lower
                && !name.to_lowercase().contains(q)
            {
                continue;
            }

            let entry = by_name
                .entry(name.to_string())
                .or_insert_with(|| (BTreeSet::new(), false, false));

            for font in family.fonts() {
                let weight = font.weight().value().round().clamp(1.0, 1000.0) as u16;
                entry.0.insert(weight);

                if font.has_weight_axis()
                    && let Some(axis) = font.axes().iter().find(|a| a.tag.to_be_bytes() == *b"wght")
                {
                    for &stop in &STANDARD_WEIGHTS {
                        let s = stop as f32;
                        if s >= axis.min && s <= axis.max {
                            entry.0.insert(stop);
                        }
                    }
                }

                match font.style() {
                    FontStyle::Normal => entry.1 = true,
                    FontStyle::Italic | FontStyle::Oblique(_) => entry.2 = true,
                }
                if font.has_italic_axis() || font.has_slant_axis() {
                    entry.2 = true;
                }
            }
        }

        by_name
            .into_iter()
            .map(|(family, (mut weight_set, has_normal, has_italic))| {
                if weight_set.is_empty() {
                    weight_set.insert(400);
                }
                let mut styles = Vec::new();
                if has_normal || !has_italic {
                    styles.push("normal".to_string());
                }
                if has_italic {
                    styles.push("italic".to_string());
                }
                FontFamilyInfo {
                    family,
                    weights: weight_set.into_iter().collect(),
                    styles,
                    source: "system".to_string(),
                    css_path: None,
                }
            })
            .collect()
    })
}

fn collect_cached_fonts(dir: &Path, query_lower: Option<&str>) -> Vec<FontFamilyInfo> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        if !is_json || !path.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<CachedFontManifest>(&raw) else {
            continue;
        };
        let family = manifest.family.trim().to_string();
        if family.is_empty() {
            continue;
        }
        if let Some(q) = query_lower
            && !family.to_lowercase().contains(q)
        {
            continue;
        }

        let mut weights: Vec<u16> = manifest.weights.into_iter().filter(|&w| w > 0).collect();
        weights.sort_unstable();
        weights.dedup();
        if weights.is_empty() {
            weights.push(400);
        }

        let styles = normalize_styles(manifest.styles, manifest.italic);

        let css_path = manifest
            .css_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|css| dir.join(css).to_string_lossy().into_owned())
            .or_else(|| {
                let sibling = path.with_extension("css");
                sibling
                    .is_file()
                    .then(|| sibling.to_string_lossy().into_owned())
            });

        out.push(FontFamilyInfo {
            family,
            weights,
            styles,
            source: "cached".to_string(),
            css_path,
        });
    }

    out
}

fn normalize_styles(styles: Option<Vec<String>>, italic: Option<bool>) -> Vec<String> {
    if let Some(raw_styles) = styles {
        let mut has_normal = false;
        let mut has_italic = false;
        let mut extras = BTreeSet::new();
        for s in raw_styles {
            let trimmed = s.trim().to_ascii_lowercase();
            match trimmed.as_str() {
                "" => {}
                "normal" => has_normal = true,
                "italic" | "oblique" => has_italic = true,
                other => {
                    extras.insert(other.to_string());
                }
            }
        }
        let mut out = Vec::new();
        if has_normal {
            out.push("normal".to_string());
        }
        if has_italic {
            out.push("italic".to_string());
        }
        out.extend(extras);
        if !out.is_empty() {
            return out;
        }
    }
    if italic == Some(true) {
        vec!["normal".to_string(), "italic".to_string()]
    } else {
        vec!["normal".to_string()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "canvas-html-fonts-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lists_common_macos_system_fonts() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let all = list_fonts(None, None);
        assert!(!all.is_empty(), "expected system fonts on macOS");
        let helv = all
            .iter()
            .find(|f| f.family.eq_ignore_ascii_case("Helvetica Neue") || f.family == "Helvetica");
        assert!(helv.is_some(), "expected Helvetica family in system fonts");
        let helv = helv.unwrap();
        assert_eq!(helv.source, "system");
        assert!(helv.css_path.is_none());
        assert!(!helv.weights.is_empty());
        assert!(helv.styles.iter().any(|s| s == "normal"));

        // Alphabetical order by lowercase family name.
        for pair in all.windows(2) {
            assert!(
                pair[0].family.to_lowercase() <= pair[1].family.to_lowercase(),
                "unsorted: {:?} before {:?}",
                pair[0].family,
                pair[1].family
            );
        }
    }

    #[test]
    fn reads_cached_manifests_ignores_malformed_and_filters_by_query() {
        let dir = temp_dir("cached");
        std::fs::write(
            dir.join("inter.json"),
            r#"{
                "family": "Inter",
                "weights": [700, 400, 500, 400],
                "italic": true,
                "cssFile": "inter.css"
            }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("helvetica.json"),
            r#"{
                "family": "Helvetica",
                "weights": [400, 700],
                "styles": ["normal"],
                "cssFile": "helvetica.css"
            }"#,
        )
        .unwrap();
        std::fs::write(dir.join("broken.json"), "{ not valid json").unwrap();
        std::fs::write(dir.join("empty-family.json"), r#"{ "family": "   " }"#).unwrap();

        let filtered = list_fonts(Some(&dir), Some("inTeR"));
        let cached_inter = filtered
            .iter()
            .find(|f| f.family == "Inter" && f.source == "cached")
            .expect("cached Inter entry");
        assert_eq!(cached_inter.weights, vec![400, 500, 700]);
        assert_eq!(cached_inter.styles, vec!["normal", "italic"]);
        assert_eq!(
            cached_inter.css_path.as_deref(),
            Some(dir.join("inter.css").to_string_lossy().as_ref())
        );

        // When a cached font shares a name with a system font, "cached" sorts before "system".
        let helv = list_fonts(Some(&dir), Some("helvetica"));
        let exact_helv: Vec<_> = helv
            .iter()
            .filter(|f| f.family.eq_ignore_ascii_case("Helvetica"))
            .collect();
        assert!(!exact_helv.is_empty());
        assert_eq!(exact_helv[0].source, "cached");
        if exact_helv.len() >= 2 {
            assert_eq!(exact_helv[1].source, "system");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
