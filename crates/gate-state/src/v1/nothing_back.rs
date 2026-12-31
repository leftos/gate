//! The nothing-back record of a worktree ([`super::nothing_back_path`]): the builds that ran on a builder and did not come
//! back whole, but for those a newer one covers.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{FormatError, parse_strict, versioned_text, write_versioned};

/// The body of a nothing-back record ([`super::nothing_back_path`]) after its `v`. Its own fields are the last build's: the
/// builder it ran on, the configuration, framework and runtime its words set, each left out when they set none, and the
/// project folders built here since, left out when there are none and read as none when absent. `others` are the earlier
/// builds that still stand, newest first, on the same terms. A build of no configuration is unknown: it may be of any.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NothingBackRecord {
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub built: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<NothingBackBuild>,
}

/// One build of a nothing-back record: the builder it ran on, and the configuration, framework and runtime its words set,
/// each left out when they set none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NothingBackBuild {
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

impl NothingBackRecord {
    /// The record of the last build `top` over the earlier builds `others`, newest first, with nothing built here since.
    #[must_use]
    pub fn of(top: NothingBackBuild, others: Vec<NothingBackBuild>) -> NothingBackRecord {
        NothingBackRecord {
            host: top.host,
            configuration: top.configuration,
            framework: top.framework,
            runtime: top.runtime,
            built: Vec::new(),
            others,
        }
    }

    /// Every build of the record, the last one first.
    #[must_use]
    pub fn builds(self) -> Vec<NothingBackBuild> {
        let top = NothingBackBuild {
            host: self.host,
            configuration: self.configuration,
            framework: self.framework,
            runtime: self.runtime,
        };
        std::iter::once(top).chain(self.others).collect()
    }
}

/// The text [`write_nothing_back`] writes for `record`.
///
/// # Errors
///
/// A record that cannot be serialized.
pub fn nothing_back_text(record: &NothingBackRecord) -> io::Result<String> {
    versioned_text(record)
}

/// Writes the nothing-back `record` at `path` whole or not at all, as `write_replacing` writes: the temp file beside
/// it is made new, a link or junction standing at its name opened as itself rather than followed, then moved over any
/// record there.
///
/// # Errors
///
/// A folder, temp file or move that fails.
pub fn write_nothing_back(path: &Path, record: &NothingBackRecord) -> io::Result<()> {
    write_versioned(path, record)
}

/// The nothing-back record a file's bytes hold, read strictly as every file of the state root is; a record without the
/// settings or the lists reads with none.
///
/// # Errors
///
/// Bytes that are not UTF-8 or not the record's format.
pub fn nothing_back_record(bytes: &[u8]) -> Result<NothingBackRecord, FormatError> {
    let text = std::str::from_utf8(bytes).map_err(|_| FormatError::Syntax("not UTF-8".to_owned()))?;
    parse_strict(text)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot read its record must fail loudly")]
mod tests {
    use super::{NothingBackBuild, NothingBackRecord, nothing_back_record, nothing_back_text};

    /// A list of other builds is written after the record's own fields and read back in its order; one that is absent reads
    /// as empty, and an empty one is left out.
    #[test]
    fn a_nothing_back_record_keeps_its_other_builds_in_order() {
        let build = |host: &str, configuration: Option<&str>| NothingBackBuild {
            host: host.to_owned(),
            configuration: configuration.map(str::to_owned),
            ..NothingBackBuild::default()
        };
        let debug = NothingBackBuild {
            framework: Some("net10.0".to_owned()),
            ..build("mac-1", Some("Debug"))
        };
        let release = build("builder", Some("Release"));
        let three = NothingBackRecord {
            built: vec!["one".to_owned()],
            ..NothingBackRecord::of(release.clone(), vec![debug, build("mac-2", None)])
        };

        let text = nothing_back_text(&three).expect("the record serializes");

        let others = r#"[{"host":"mac-1","configuration":"Debug","framework":"net10.0"},{"host":"mac-2"}]"#;
        let expected = format!(r#"{{"v":1,"host":"builder","configuration":"Release","built":["one"],"others":{others}}}"#);
        assert_eq!(text, expected);
        assert_eq!(nothing_back_record(text.as_bytes()).expect("the record reads"), three);

        let alone = r#"{"v":1,"host":"builder","configuration":"Release"}"#;
        let read = nothing_back_record(alone.as_bytes()).expect("a record without the list");
        assert_eq!(read, NothingBackRecord::of(release, Vec::new()), "an absent list reads as empty");
        assert_eq!(
            nothing_back_text(&read).expect("the record serializes"),
            alone,
            "an empty list is left out"
        );
    }
}
