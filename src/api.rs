//! Titles other mods show for a set of chunks, and biome title suppression; callable from any thread.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Mutex, MutexGuard};

pub const MAX_REGIONS_PER_SOURCE: usize = 64;
pub const MAX_CHUNKS_PER_SOURCE: usize = 4096;
pub const MAX_CHUNKS_TOTAL: usize = 16384;
/// The longest source or region id, in characters.
pub const MAX_ID_CHARS: usize = 64;
/// Titles and subtitles are cut to this many characters.
pub const MAX_TEXT_CHARS: usize = 64;

/// A set of chunks with the title shown on entering it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Region {
    /// Unique within its source.
    pub id: String,
    /// Such as `minecraft:overworld`; `minecraft:` may be left out.
    pub dimension: String,
    /// `[chunk_x, chunk_z]`; repeats are ignored.
    pub chunks: Vec<[i32; 2]>,
    /// Shown as given, so pass it already translated.
    pub title: String,
    /// A smaller second line; empty for none.
    pub subtitle: String,
    /// `0xRRGGBB`; `None` uses the biome title colour setting.
    pub color: Option<u32>,
}

impl Region {
    pub fn chunks(
        id: impl Into<String>,
        dimension: impl Into<String>,
        chunks: Vec<[i32; 2]>,
        title: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            dimension: dimension.into(),
            chunks,
            title: title.into(),
            subtitle: String::new(),
            color: None,
        }
    }

    pub fn subtitle(mut self, text: impl Into<String>) -> Self {
        self.subtitle = text.into();
        self
    }

    pub fn color(mut self, rgb: u32) -> Self {
        self.color = Some(rgb);
        self
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub source: String,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub color: Option<u32>,
}

struct Stored {
    id: String,
    dimension: String,
    chunks: HashSet<[i32; 2]>,
    title: String,
    subtitle: String,
    color: Option<u32>,
}

struct Registry {
    regions: BTreeMap<String, Vec<Stored>>,
    suppressors: BTreeSet<String>,
}

impl Registry {
    const fn new() -> Self {
        Self {
            regions: BTreeMap::new(),
            suppressors: BTreeSet::new(),
        }
    }

    fn replace(&mut self, source: &str, regions: Vec<Region>) -> usize {
        self.regions.remove(source);
        if !valid_id(source) {
            return 0;
        }
        let others: usize = self
            .regions
            .values()
            .flatten()
            .map(|r| r.chunks.len())
            .sum();
        let mut room = MAX_CHUNKS_PER_SOURCE.min(MAX_CHUNKS_TOTAL.saturating_sub(others));
        let mut kept: Vec<Stored> = Vec::new();
        for region in regions {
            if kept.len() == MAX_REGIONS_PER_SOURCE {
                break;
            }
            if !valid_id(&region.id) || kept.iter().any(|k| k.id == region.id) {
                continue;
            }
            let chunks: HashSet<[i32; 2]> = region.chunks.into_iter().collect();
            if chunks.is_empty() || chunks.len() > room {
                continue;
            }
            room -= chunks.len();
            kept.push(Stored {
                id: region.id,
                dimension: full_dimension(&region.dimension),
                chunks,
                title: cut(&region.title),
                subtitle: cut(&region.subtitle),
                color: region.color.map(|c| c & 0xFF_FFFF),
            });
        }
        let count = kept.len();
        if count > 0 {
            self.regions.insert(source.to_owned(), kept);
        }
        count
    }

    fn suppress(&mut self, source: &str, on: bool) {
        if !on {
            self.suppressors.remove(source);
        } else if valid_id(source) && !self.suppressors.contains(source) {
            self.suppressors.insert(source.to_owned());
        }
    }

    fn clear(&mut self, source: &str) {
        self.regions.remove(source);
        self.suppressors.remove(source);
    }

    fn at(&self, dimension: &str, chunk: [i32; 2]) -> Option<Hit> {
        let dimension = full_dimension(dimension);
        self.regions.iter().find_map(|(source, regions)| {
            let region = regions
                .iter()
                .find(|r| r.dimension == dimension && r.chunks.contains(&chunk))?;
            Some(Hit {
                source: source.clone(),
                id: region.id.clone(),
                title: region.title.clone(),
                subtitle: region.subtitle.clone(),
                color: region.color,
            })
        })
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().count() <= MAX_ID_CHARS
}

fn cut(text: &str) -> String {
    text.chars().take(MAX_TEXT_CHARS).collect()
}

fn full_dimension(id: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    }
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry::new());

fn registry() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Makes `regions` all of `source`'s list and returns how many were kept; dropped on logout.
///
/// A region is left out whole if its id is empty, too long or repeated, or its chunks are none or do not fit.
pub fn replace(source: &str, regions: Vec<Region>) -> usize {
    registry().replace(source, regions)
}

/// Removes all of `source`'s regions and its biome title suppression.
pub fn clear(source: &str) {
    registry().clear(source);
}

/// While any source has it on, biome titles and their sound are hidden whatever the player's setting says; dropped on logout.
///
/// Dimension and region titles still show. An empty or too long `source` is ignored.
pub fn suppress_biomes(source: &str, on: bool) {
    registry().suppress(source, on);
}

/// The first source hiding biome titles, by name.
pub(crate) fn biome_suppressor() -> Option<String> {
    registry().suppressors.first().cloned()
}

pub(crate) fn biomes_suppressed() -> bool {
    !registry().suppressors.is_empty()
}

/// The first match by source name, then list order.
pub(crate) fn at(dimension: &str, chunk: [i32; 2]) -> Option<Hit> {
    registry().at(dimension, chunk)
}

pub(crate) fn clear_all() {
    let mut registry = registry();
    registry.regions.clear();
    registry.suppressors.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    const OVERWORLD: &str = "minecraft:overworld";

    fn region(id: &str, chunks: Vec<[i32; 2]>) -> Region {
        Region::chunks(id, OVERWORLD, chunks, id)
    }

    fn row(len: usize, z: i32) -> Vec<[i32; 2]> {
        (0..len as i32).map(|x| [x, z]).collect()
    }

    fn id_at(registry: &Registry, chunk: [i32; 2]) -> Option<String> {
        registry.at(OVERWORLD, chunk).map(|h| h.id)
    }

    #[test]
    fn replace_swaps_only_its_own_source() {
        let mut r = Registry::new();
        assert_eq!(r.replace("a", vec![region("one", vec![[0, 0]])]), 1);
        assert_eq!(r.replace("b", vec![region("two", vec![[1, 0]])]), 1);
        assert_eq!(r.replace("a", vec![region("three", vec![[2, 0]])]), 1);
        assert_eq!(id_at(&r, [0, 0]), None);
        assert_eq!(id_at(&r, [1, 0]).as_deref(), Some("two"));
        assert_eq!(id_at(&r, [2, 0]).as_deref(), Some("three"));
        assert_eq!(r.replace("a", Vec::new()), 0);
        assert_eq!(id_at(&r, [2, 0]), None);
        assert_eq!(id_at(&r, [1, 0]).as_deref(), Some("two"));
    }

    #[test]
    fn a_region_that_does_not_fit_is_left_out_whole() {
        let mut r = Registry::new();
        let kept = r.replace(
            "a",
            vec![
                region("big", row(MAX_CHUNKS_PER_SOURCE - 1, 0)),
                region("two", row(2, 1)),
                region("last", row(1, 2)),
            ],
        );
        assert_eq!(kept, 2);
        assert_eq!(id_at(&r, [0, 1]), None);
        assert_eq!(id_at(&r, [0, 2]).as_deref(), Some("last"));
    }

    #[test]
    fn all_sources_share_the_total_chunk_cap() {
        let mut r = Registry::new();
        for (z, source) in ["a", "b", "c", "d"].into_iter().enumerate() {
            let full = region(source, row(MAX_CHUNKS_PER_SOURCE, z as i32));
            assert_eq!(r.replace(source, vec![full]), 1);
        }
        assert_eq!(MAX_CHUNKS_PER_SOURCE * 4, MAX_CHUNKS_TOTAL);
        assert_eq!(r.replace("e", vec![region("e", vec![[0, 9]])]), 0);
        assert_eq!(r.replace("a", vec![region("a", vec![[0, 0]])]), 1);
        assert_eq!(r.replace("e", vec![region("e", vec![[0, 9]])]), 1);
    }

    #[test]
    fn bad_ids_empty_regions_and_extras_are_refused() {
        let mut r = Registry::new();
        let long = "x".repeat(MAX_ID_CHARS + 1);
        assert_eq!(r.replace("", vec![region("one", vec![[0, 0]])]), 0);
        assert_eq!(r.replace(&long, vec![region("one", vec![[0, 0]])]), 0);
        let kept = r.replace(
            "a",
            vec![
                region("", vec![[0, 0]]),
                region(&long, vec![[0, 0]]),
                region("none", Vec::new()),
                region("one", vec![[1, 0], [1, 0]]),
                region("one", vec![[2, 0]]),
            ],
        );
        assert_eq!(kept, 1);
        assert_eq!(id_at(&r, [0, 0]), None);
        assert_eq!(id_at(&r, [2, 0]), None);
        let many = (0..=MAX_REGIONS_PER_SOURCE)
            .map(|i| region(&format!("r{i}"), vec![[i as i32, 5]]))
            .collect();
        assert_eq!(r.replace("a", many), MAX_REGIONS_PER_SOURCE);
    }

    #[test]
    fn text_is_cut_and_colour_masked() {
        let mut r = Registry::new();
        let long = "é".repeat(MAX_TEXT_CHARS + 5);
        let given = Region::chunks("one", OVERWORLD, vec![[0, 0]], long.clone())
            .subtitle(long)
            .color(0xFF12_3456);
        r.replace("a", vec![given]);
        let hit = r.at(OVERWORLD, [0, 0]).expect("inside");
        assert_eq!(hit.title.chars().count(), MAX_TEXT_CHARS);
        assert_eq!(hit.subtitle.chars().count(), MAX_TEXT_CHARS);
        assert_eq!(hit.color, Some(0x12_3456));
        assert_eq!(hit.source, "a");
    }

    #[test]
    fn membership_follows_dimension_and_negative_chunks() {
        let mut r = Registry::new();
        r.replace(
            "a",
            vec![Region::chunks("n", "the_nether", vec![[-1, -7]], "N")],
        );
        assert!(r.at("minecraft:the_nether", [-1, -7]).is_some());
        assert!(r.at("the_nether", [-1, -7]).is_some());
        assert!(r.at(OVERWORLD, [-1, -7]).is_none());
        assert!(r.at("minecraft:the_nether", [-7, -1]).is_none());
        assert!(r.at("other:the_nether", [-1, -7]).is_none());
    }

    #[test]
    fn overlaps_go_to_the_first_source_then_list_order() {
        let mut r = Registry::new();
        r.replace("b", vec![region("later", vec![[0, 0]])]);
        r.replace(
            "a",
            vec![
                region("first", vec![[0, 0]]),
                region("second", vec![[0, 0]]),
            ],
        );
        assert_eq!(id_at(&r, [0, 0]).as_deref(), Some("first"));
    }

    #[test]
    fn nothing_registered_matches_nothing() {
        let r = Registry::new();
        assert_eq!(r.at(OVERWORLD, [0, 0]), None);
    }

    #[test]
    fn any_source_suppresses_until_each_turns_it_off_or_is_cleared() {
        let mut r = Registry::new();
        assert!(r.suppressors.is_empty());
        r.suppress("b", true);
        r.suppress("a", true);
        r.suppress("a", true);
        assert_eq!(r.suppressors.first().map(String::as_str), Some("a"));
        r.suppress("a", false);
        assert_eq!(r.suppressors.first().map(String::as_str), Some("b"));
        r.suppress("c", false);
        assert_eq!(r.suppressors.len(), 1);
        r.clear("b");
        assert!(r.suppressors.is_empty());
    }

    #[test]
    fn suppression_takes_the_ids_regions_take_and_keeps_them() {
        let mut r = Registry::new();
        r.suppress("", true);
        r.suppress(&"x".repeat(MAX_ID_CHARS + 1), true);
        assert!(r.suppressors.is_empty());
        r.replace("a", vec![region("one", vec![[0, 0]])]);
        r.suppress("a", true);
        r.replace("a", vec![region("two", vec![[0, 0]])]);
        assert!(r.suppressors.contains("a"));
        assert_eq!(id_at(&r, [0, 0]).as_deref(), Some("two"));
        r.suppress("a", false);
        assert_eq!(id_at(&r, [0, 0]).as_deref(), Some("two"));
    }

    #[test]
    fn the_public_functions_share_one_registry() {
        suppress_biomes("api_a", true);
        assert!(biomes_suppressed());
        clear("api_a");
        assert!(!biomes_suppressed());
        suppress_biomes("api_b", true);
        assert_eq!(biome_suppressor().as_deref(), Some("api_b"));
        clear_all();
        assert_eq!(biome_suppressor(), None);
        assert_eq!(replace("api_a", vec![region("one", vec![[900, 900]])]), 1);
        assert_eq!(replace("api_b", vec![region("two", vec![[901, 900]])]), 1);
        clear("api_a");
        assert!(at(OVERWORLD, [900, 900]).is_none());
        assert!(at(OVERWORLD, [901, 900]).is_some());
        clear_all();
        assert!(at(OVERWORLD, [901, 900]).is_none());
    }
}
