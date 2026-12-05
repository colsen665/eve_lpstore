//! The four files kept in the data directory, and reading them back into a `StaticData`.

use super::agents::AgentRow;
use super::{StaticData, StaticDataError, SystemInfo};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const REGIONS_CACHE_FILE: &str = "regions.json";

const CORPORATIONS_CACHE_FILE: &str = "corporations.json";

const TYPES_CACHE_FILE: &str = "types.json";

const SECURITY_CACHE_FILE: &str = "corporation_agent_stations.json";

/// A single region entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RegionEntry {
    pub(super) region_id: i32,
    pub(super) name: String,
}

/// A single corporation entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CorporationEntry {
    pub(super) corporation_id: i32,
    pub(super) name: String,
}

/// A single type entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TypeEntry {
    pub(super) type_id: i32,
    pub(super) name: String,
}

/// The agent data cached from the SDE.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AgentCache {
    /// Bumped whenever the meaning of a stored field changes, so an old cache is refetched rather
    /// than read with the new shape. Version 2 added the owning region to each system. A cache
    /// written before this field existed has no key, which `serde(default)` reads as zero.
    #[serde(default)]
    pub(super) version: u32,
    pub(super) corporations: Vec<(i32, Vec<AgentRow>)>,
    pub(super) divisions: Vec<(i32, String)>,
    pub(super) agent_types: Vec<(i32, String)>,
    /// Id, name, true security, region and constellation.
    pub(super) systems: Vec<(i32, String, f64, i32, i32)>,
    pub(super) corporation_factions: Vec<(i32, i32)>,
    pub(super) factions: Vec<(i32, String)>,
    pub(super) stations: Vec<(i64, i32)>,
    /// Stargate connections, one entry per direction the archive lists, so both ways round for a
    /// gate between two systems.
    pub(super) gates: Vec<(i32, i32)>,
}

/// The shape `load` expects in the cached agent data. A file from an older build, or one written
/// before the version field existed, is treated as missing: the caller is then asked to download,
/// which is cheaper than silently reading a mapping that is not there.
///
/// Version 2 added each system's region, version 3 its constellation and the stargate connections.
pub(super) const AGENT_CACHE_VERSION: u32 = 3;

impl StaticData {
    /// The static data on disk under `data`, or `None` when it has to be downloaded: a file is
    /// missing, or the agent file is from an older build or cannot be read. An error means the
    /// files are there and current and still do not load, which a download is also the way past.
    ///
    /// Callers ask this before downloading, because a download is the whole static data archive,
    /// about 100 MB, and is worth saying so before it starts. The agent file is read once, for its
    /// version and for its contents: a cache from an older build exists and is the wrong shape, and
    /// the version field is how that is told apart.
    pub fn load_cached(data: &Path) -> Result<Option<Self>, StaticDataError> {
        let files = Self::files(data);
        if !files.iter().all(|path| path.exists()) {
            return Ok(None);
        }
        let Ok(agent_text) = std::fs::read_to_string(&files[3]) else {
            return Ok(None);
        };
        if agent_cache_version(&agent_text) != Some(AGENT_CACHE_VERSION) {
            return Ok(None);
        }
        Self::load_from_disk(&files, &agent_text).map(Some)
    }

    /// Download the archive, replace the four files under `data` with what it holds, and read
    /// them back.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn download(data: &Path) -> Result<Self, StaticDataError> {
        Self::download_and_cache(data).await?;
        let files = Self::files(data);
        let agent_text =
            std::fs::read_to_string(&files[3]).map_err(|source| StaticDataError::Io {
                path: files[3].clone(),
                source,
            })?;
        Self::load_from_disk(&files, &agent_text)
    }

    /// The file holding the region names.
    fn regions_path(data: &Path) -> PathBuf {
        data.join(REGIONS_CACHE_FILE)
    }

    /// The file holding the corporation names.
    fn corporations_path(data: &Path) -> PathBuf {
        data.join(CORPORATIONS_CACHE_FILE)
    }

    /// The file holding the type names.
    fn types_path(data: &Path) -> PathBuf {
        data.join(TYPES_CACHE_FILE)
    }

    /// The file holding the agent, faction, system, and station data.
    fn security_path(data: &Path) -> PathBuf {
        data.join(SECURITY_CACHE_FILE)
    }

    /// The four files [`load_cached`](Self::load_cached) reads, in the order it reads them.
    pub(super) fn files(data: &Path) -> [PathBuf; 4] {
        [
            Self::regions_path(data),
            Self::corporations_path(data),
            Self::types_path(data),
            Self::security_path(data),
        ]
    }

    /// Load regions, corporations, and types from the first three of `files`, and the agent cache
    /// from `agent_text`, which the caller has already read from the fourth. The texts are parsed
    /// by [`from_texts`](Self::from_texts), and an error naming an input is renamed to its file.
    fn load_from_disk(files: &[PathBuf; 4], agent_text: &str) -> Result<Self, StaticDataError> {
        let [regions_path, corporations_path, types_path, security_path] = files;
        let read = |path: &Path| {
            std::fs::read_to_string(path).map_err(|source| StaticDataError::Io {
                path: path.to_path_buf(),
                source,
            })
        };
        let regions = read(regions_path)?;
        let corporations = read(corporations_path)?;
        let types = read(types_path)?;
        Self::from_texts(&regions, &corporations, &types, agent_text).map_err(|error| match error {
            StaticDataError::Input { input, source } => StaticDataError::Json {
                path: match input {
                    "regions" => regions_path,
                    "corporations" => corporations_path,
                    "types" => types_path,
                    _ => security_path,
                }
                .clone(),
                source,
            },
            other => other,
        })
    }

    /// Build the static data from the texts of the four files, as [`files`](Self::files) lists
    /// them: the region, corporation and type names, and the agent file. This reads no file, so a
    /// build without a data directory, such as the browser one, can pass in what it fetched.
    ///
    /// A text that does not parse gives [`StaticDataError::Input`] naming it as `regions`,
    /// `corporations`, `types` or `agents`. An agent file from another version gives
    /// [`StaticDataError::AgentCacheVersion`] instead of being read in the wrong shape: native
    /// loading treats that file as missing and downloads, and with only texts there is nothing
    /// to download, so the caller is told to supply a current one.
    pub fn from_texts(
        regions_text: &str,
        corporations_text: &str,
        types_text: &str,
        agent_text: &str,
    ) -> Result<Self, StaticDataError> {
        let region_entries: Vec<RegionEntry> = parse_text("regions", regions_text)?;
        let mut regions = HashMap::with_capacity(region_entries.len());
        let mut region_names_by_id = HashMap::with_capacity(region_entries.len());
        for entry in region_entries {
            regions.insert(entry.name.to_lowercase(), entry.region_id);
            region_names_by_id.insert(entry.region_id, entry.name);
        }

        let corporation_entries: Vec<CorporationEntry> =
            parse_text("corporations", corporations_text)?;
        let mut corporations = HashMap::with_capacity(corporation_entries.len());
        let mut corporation_names_by_id = HashMap::with_capacity(corporation_entries.len());
        for entry in corporation_entries {
            corporations.insert(entry.name.to_lowercase(), entry.corporation_id);
            corporation_names_by_id.insert(entry.corporation_id, entry.name);
        }

        let type_entries: Vec<TypeEntry> = parse_text("types", types_text)?;
        let types = type_entries
            .into_iter()
            .map(|entry| (entry.type_id, entry.name))
            .collect();

        // Checked before the full parse: an older file is the wrong shape and would fail there
        // with an error about a missing field, not about its version.
        if let Some(version) = agent_cache_version(agent_text)
            && version != AGENT_CACHE_VERSION
        {
            return Err(StaticDataError::AgentCacheVersion {
                found: version,
                expected: AGENT_CACHE_VERSION,
            });
        }
        let agents: AgentCache = parse_text("agents", agent_text)?;
        // Derived from `agents.systems` and `agents.gates`, which the struct below then moves.
        let constellation_members = Self::constellation_index(
            &agents
                .systems
                .iter()
                .map(|(id, _, _, _, constellation)| (*id, *constellation))
                .collect::<Vec<_>>(),
        );
        let neighbours = Self::neighbour_map(&agents.gates);

        Ok(Self {
            regions,
            region_names_by_id,
            corporations,
            corporation_names_by_id,
            types,
            corporation_agents: agents.corporations.into_iter().collect(),
            divisions: agents.divisions,
            agent_types: agents.agent_types,
            corporation_factions: agents.corporation_factions.into_iter().collect(),
            factions: agents.factions,
            stations: agents.stations,
            systems: agents
                .systems
                .into_iter()
                .map(|(id, name, true_sec, region_id, constellation_id)| {
                    let system = SystemInfo {
                        name,
                        true_sec,
                        region_id,
                        constellation_id,
                    };
                    (id, system)
                })
                .collect(),
            neighbours,
            constellation_members,
            burner_spreads: Mutex::new(HashMap::new()),
        })
    }
}

/// Writes `value` to `path` as indented JSON.
#[cfg(not(target_arch = "wasm32"))]
pub(super) async fn write_json<T: Serialize>(
    path: &Path,
    value: &T,
) -> Result<(), StaticDataError> {
    let text = serde_json::to_string_pretty(value).map_err(|source| StaticDataError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    tokio::fs::write(path, text)
        .await
        .map_err(|source| StaticDataError::Io {
            path: path.to_path_buf(),
            source,
        })
}

/// The version recorded in the agent file's text, or `None` when it is not JSON. A file from
/// before the version field existed reports zero, not `None`.
fn agent_cache_version(text: &str) -> Option<u32> {
    #[derive(Deserialize)]
    struct VersionOnly {
        #[serde(default)]
        version: u32,
    }
    serde_json::from_str::<VersionOnly>(text)
        .ok()
        .map(|parsed| parsed.version)
}

/// Parses the text of one input, naming `input` in the error.
fn parse_text<T: DeserializeOwned>(input: &'static str, text: &str) -> Result<T, StaticDataError> {
    serde_json::from_str(text).map_err(|source| StaticDataError::Input { input, source })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::static_data::fixtures::{FOUR_SYSTEMS, fixture_with_agents_and_gates};

    /// Every field but `burner_spreads`, which is a memo filled while the data is used and so says
    /// nothing about what was loaded.
    impl PartialEq for StaticData {
        fn eq(&self, other: &Self) -> bool {
            self.regions == other.regions
                && self.region_names_by_id == other.region_names_by_id
                && self.corporations == other.corporations
                && self.corporation_names_by_id == other.corporation_names_by_id
                && self.types == other.types
                && self.corporation_agents == other.corporation_agents
                && self.divisions == other.divisions
                && self.agent_types == other.agent_types
                && self.systems == other.systems
                && self.constellation_members == other.constellation_members
                && self.neighbours == other.neighbours
                && self.corporation_factions == other.corporation_factions
                && self.factions == other.factions
                && self.stations == other.stations
        }
    }

    /// The four texts of a data directory holding the fixture's systems, gates and agents, plus a
    /// few names, a faction and a station.
    fn fixture_texts() -> [String; 4] {
        let data = fixture_with_agents_and_gates(
            &FOUR_SYSTEMS,
            &[(1, 2), (2, 3), (3, 4)],
            &[(500, 1, 3, 22, 2), (500, 4, 1, 24, 1), (501, 2, 2, 23, 2)],
        );
        let mut systems: Vec<_> = data
            .systems
            .iter()
            .map(|(id, s)| {
                (
                    *id,
                    s.name.clone(),
                    s.true_sec,
                    s.region_id,
                    s.constellation_id,
                )
            })
            .collect();
        systems.sort_by_key(|row| row.0);
        let agents = AgentCache {
            version: AGENT_CACHE_VERSION,
            corporations: data.corporation_agents.clone().into_iter().collect(),
            divisions: data.divisions.clone(),
            agent_types: data.agent_types.clone(),
            systems,
            corporation_factions: vec![(500, 9)],
            factions: vec![(9, "Test Faction".to_string())],
            stations: vec![(60000001, 1)],
            gates: data
                .neighbours
                .iter()
                .flat_map(|(from, to)| to.iter().map(|to| (*from, *to)))
                .collect(),
        };
        [
            r#"[{"region_id":7,"name":"The Forge"},{"region_id":8,"name":"Domain"}]"#.to_string(),
            r#"[{"corporation_id":500,"name":"Alpha Corp"},{"corporation_id":501,"name":"Beta"}]"#
                .to_string(),
            r#"[{"type_id":34,"name":"Tritanium"}]"#.to_string(),
            serde_json::to_string(&agents).unwrap(),
        ]
    }

    /// A data directory under the system temp directory, emptied first.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eve_lpstore_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The smallest agent file of the current version that loads.
    fn current_agent_file() -> String {
        format!(
            r#"{{"version":{AGENT_CACHE_VERSION},"corporations":[],"divisions":[],"agent_types":[],"systems":[],"corporation_factions":[],"factions":[],"stations":[],"gates":[]}}"#
        )
    }

    #[test]
    fn a_damaged_cache_file_is_named_in_the_error() {
        // `load_cached` never downloads, so this cannot turn into a 100 MB fetch.
        let dir = scratch("damaged_cache");
        let [regions, corporations, types, security] = StaticData::files(&dir);
        for path in [&regions, &corporations] {
            std::fs::write(path, "[]").unwrap();
        }
        std::fs::write(&types, "not json").unwrap();
        std::fs::write(&security, current_agent_file()).unwrap();
        let error = StaticData::load_cached(&dir)
            .err()
            .expect("the types file does not parse");
        let named = types.display().to_string();
        assert!(
            error.to_string().starts_with(&format!("{named}: ")),
            "{error}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_cached_agent_version_is_read_from_the_text() {
        // A file from before the version field existed reads as zero, not unreadable.
        assert_eq!(agent_cache_version(r#"{"corporations":[]}"#), Some(0));
        // The previous shape, which has each system's region but no constellation or gates.
        assert_eq!(agent_cache_version(r#"{"version":2}"#), Some(2));
        assert_eq!(
            agent_cache_version(&current_agent_file()),
            Some(AGENT_CACHE_VERSION)
        );
        assert_eq!(agent_cache_version("not json"), None);
    }

    #[test]
    fn a_stale_or_incomplete_cache_has_to_be_downloaded() {
        let dir = scratch("stale");
        for path in StaticData::files(&dir) {
            std::fs::write(path, "[]").unwrap();
        }
        // A version 2 file exists but is stale, which is the case the check is for. All four
        // files exist, so a check on existence alone would say yes and then read a mapping that
        // is not there.
        std::fs::write(StaticData::security_path(&dir), r#"{"version":2}"#).unwrap();
        assert!(matches!(StaticData::load_cached(&dir), Ok(None)), "stale");
        std::fs::write(StaticData::security_path(&dir), "not json").unwrap();
        assert!(
            matches!(StaticData::load_cached(&dir), Ok(None)),
            "unreadable"
        );
        std::fs::write(StaticData::security_path(&dir), current_agent_file()).unwrap();
        assert!(
            matches!(StaticData::load_cached(&dir), Ok(Some(_))),
            "current"
        );
        std::fs::remove_file(StaticData::types_path(&dir)).unwrap();
        assert!(
            matches!(StaticData::load_cached(&dir), Ok(None)),
            "a file missing"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn texts_give_the_same_data_as_the_files_holding_them() {
        let texts = fixture_texts();
        let dir = scratch("from_texts");
        for (path, text) in StaticData::files(&dir).iter().zip(&texts) {
            std::fs::write(path, text).unwrap();
        }
        let from_files = StaticData::load_cached(&dir)
            .unwrap()
            .expect("current files");
        let [regions, corporations, types, agents] = &texts;
        let from_texts = StaticData::from_texts(regions, corporations, types, agents).unwrap();
        // The comparison is the field-wise `PartialEq` above, so it covers everything loaded.
        assert!(from_files == from_texts);
        // Guard against comparing two empty values.
        assert_eq!(from_texts.region_id("the forge"), Some(7));
        assert_eq!(from_texts.system_name(3).map(String::as_str), Some("C"));
        assert_eq!(from_texts.neighbours.len(), 4);
        assert_eq!(from_texts.corporation_agents.len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_malformed_text_is_named_by_its_input() {
        let [regions, corporations, types, agents] = fixture_texts();
        let texts = [&regions, &corporations, &types, &agents];
        for (index, name) in ["regions", "corporations", "types", "agents"]
            .into_iter()
            .enumerate()
        {
            let mut given = texts.map(String::as_str);
            given[index] = "not json";
            let error = StaticData::from_texts(given[0], given[1], given[2], given[3])
                .err()
                .expect("one text does not parse");
            assert!(
                matches!(&error, StaticDataError::Input { input, .. } if *input == name),
                "{name}: {error}"
            );
            assert!(error.to_string().starts_with(&format!("{name}: ")));
        }
    }

    #[test]
    fn an_agent_text_of_another_version_is_refused() {
        let [regions, corporations, types, _] = fixture_texts();
        let error = StaticData::from_texts(&regions, &corporations, &types, r#"{"version":2}"#)
            .err()
            .expect("a stale agent file");
        assert!(
            matches!(
                error,
                StaticDataError::AgentCacheVersion {
                    found: 2,
                    expected: AGENT_CACHE_VERSION
                }
            ),
            "{error}"
        );
    }
}
