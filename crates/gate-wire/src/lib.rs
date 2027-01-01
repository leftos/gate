//! The box request payload both the PC client and every box parse: the payload of a `gate box` call, one base64 word
//! (standard alphabet, padded) of UTF-8 JSON holding an object, as the remote client sends it as the first line of the
//! call's standard input. Keys are read by their exact name; keys no verb reads are ignored. Its path rules follow the
//! box's [`PathForm`]. It also holds the stamped line of a run's log ([`stamp`]) and the builder drain's rules
//! ([`drain`]). Nothing here touches the operating system but [`stamp::now`], [`stamp::local`] and
//! [`drain::Clock::of`], which read the clock and the system time zone, so it builds for every box.
#![expect(
    clippy::missing_errors_doc,
    reason = "each reader's own doc names the usage line it refuses with, as the parser's docs always have"
)]

use std::io;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gate_args::{EnvRefusal, MAX_WHOLE_NUMBER, MOST_ENV_BYTES, MOST_ENV_NAMES, env_refusal, over_cap, repeated_name, shown_name};
/// The lock name rule, one function for the PC's `--lock` parse and each box's read of `RunLock`.
pub use gate_args::{MOST_LOCK_NAME_CHARS, is_lock_name};
use gate_router::warm::MOST_COMMANDS;
pub use gate_router::{GATE_FOLDER_MARK, escaped};
use gate_router::{is_layout_name, repo_name};
use jiff::SignedDuration;
use serde_json::{Map, Value};

pub mod commit_memory;
pub mod drain;
pub mod floor;
pub mod load;
pub use floor::{FloorMarks, GIB, floor_marks};
pub mod slots;
pub mod stamp;

/// The start of the line a macOS box says on standard error when a run's cross build ended without bringing its
/// Windows outputs back: it failed, or it left a program the PC cannot run among them.
pub const CROSS_BUILD_START: &str = "gate: the cross build for ";
/// The end of that line ([`CROSS_BUILD_START`]).
pub const CROSS_NOT_BROUGHT_BACK: &str = "; the Windows outputs were not brought back";

/// Whether `line` is the line a box says when a run's cross build ended without bringing its Windows outputs back
/// ([`CROSS_BUILD_START`], [`CROSS_NOT_BROUGHT_BACK`]).
#[must_use]
pub fn is_cross_not_brought_back(line: &str) -> bool {
    line.starts_with(CROSS_BUILD_START) && line.ends_with(CROSS_NOT_BROUGHT_BACK)
}

/// The start of the line a macOS box says on its `gat` stream just before a run's cross build starts: the runtime the
/// build is for follows, then `: ` and the words the build runs.
pub const CROSS_STEP_START: &str = "gate: cross build for ";

/// Whether `line` is the line a box says just before a run's cross build starts ([`CROSS_STEP_START`]); the PC's
/// failure scan counts no `out` or `err` line after it, since a failed cross build keeps the command's status.
#[must_use]
pub fn is_cross_step_start(line: &str) -> bool {
    line.starts_with(CROSS_STEP_START)
}

/// The commit this build was made from, from `GATE_BUILD_ID` at compile time; `None` for a build made without one, or
/// with an empty one.
const BUILD_ID: Option<&str> = option_env!("GATE_BUILD_ID");

/// The version this build names itself by: `<package version>+<build id>` for a build `tools/install.ps1` made, else
/// `<package version>+dev`, and `+seams` after either for a build with the `test-seams` feature, as `SEAMS` says. Two builds
/// of one package version are told apart by the id, so a builder running another build of it is refused as one running
/// another version, and a hand-built `+dev` compares equal only to another `+dev`. The gate, its desktop helper and every
/// box name themselves by it.
#[must_use]
pub fn build_version() -> String {
    version_text(BUILD_ID) + SEAMS
}

/// `+seams` for a build with this crate's `test-seams` feature, nothing for one without it: a build with the test seams
/// installed beside a clean one of the same commit and id is another version, so the exact match of a push, a routing
/// and a box's own preflight refuses it.
const SEAMS: &str = if cfg!(feature = "test-seams") { "+seams" } else { "" };

/// The version a build with the id `id` names itself by: `<package version>+<id>`, or `<package version>+dev` for no
/// id or an empty one.
fn version_text(id: Option<&str>) -> String {
    match id {
        Some(id) if !id.is_empty() => format!("{}+{id}", env!("CARGO_PKG_VERSION")),
        _ => format!("{}+dev", env!("CARGO_PKG_VERSION")),
    }
}

/// The version a tool probe's program wrote: the first version of the first non-blank line of its standard output, or
/// of its standard error when its standard output holds nothing but blanks ([`first_version`]). Only that line is read:
/// a tool's later lines may name another program's version, as ffmpeg's `built with gcc 14.2.0` does.
#[must_use]
pub fn version_of(stdout: &str, stderr: &str) -> Option<String> {
    let chosen = if stdout.trim().is_empty() { stderr } else { stdout };
    chosen.lines().find(|line| !line.trim().is_empty()).and_then(first_version)
}

/// The first version `text` spells: the first run of two or more dot-separated runs of ASCII digits, after an optional
/// `v`, that starts no word or number already begun (so not after a letter, a digit or a `.`), cut to its first three
/// numbers; what follows it, such as a `-` build label, is no part of it. `None` when there is no such run, or when a
/// number of the first one has more than [`MAX_PART_DIGITS`] digits.
#[must_use]
pub fn first_version(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let parts = (0..bytes.len())
        .filter(|&at| starts_number(bytes, at))
        .find_map(|at| dotted(&text[at..]))?;
    let readable = parts.iter().all(|part| part.len() <= MAX_PART_DIGITS);
    readable.then(|| parts[..parts.len().min(3)].join("."))
}

/// Whether a version may start at `at` in `bytes`: a digit not after a letter, a digit or a `.`, or after a `v` that
/// is itself not after one of them.
fn starts_number(bytes: &[u8], at: usize) -> bool {
    let free = |before: Option<&u8>| before.is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'.');
    let before = at.checked_sub(1).and_then(|index| bytes.get(index));
    bytes[at].is_ascii_digit()
        && match before {
            Some(b'v' | b'V') => free(at.checked_sub(2).and_then(|index| bytes.get(index))),
            _ => free(before),
        }
}

/// The dot-separated runs of digits `text` starts with, up to the first empty one, when there are two or more; `None`
/// when there are fewer.
fn dotted(text: &str) -> Option<Vec<&str>> {
    let end = text
        .find(|character: char| !character.is_ascii_digit() && character != '.')
        .unwrap_or(text.len());
    let parts: Vec<&str> = text[..end].split('.').take_while(|part| !part.is_empty()).collect();
    (parts.len() >= 2).then_some(parts)
}

/// The most digits a part of a version may have: a longer one is no version the client could compare.
pub const MAX_PART_DIGITS: usize = 10;

/// The extension of an outputs archive's name.
pub const SUFFIX: &str = ".tar.zst";

/// The hex digits of a SHA-256 as the gate writes it.
pub const SHA256_DIGITS: usize = 64;

/// The most siblings a repo may declare.
pub const MOST_SIBLINGS: usize = 8;

/// Whether `text` is exactly `digits` lower-case hex digits, with nothing before or after them.
#[must_use]
pub fn is_lower_hex(text: &str, digits: usize) -> bool {
    text.len() == digits && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `bytes` as lower-case hex, two digits a byte, as the gate writes a SHA-256 or a proof.
#[must_use]
pub fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
        hex.push(char::from(DIGITS[usize::from(byte & 0xf)]));
    }
    hex
}

/// The layout record's text for a work folder holding one repo's tree, checked out in the work folder itself.
pub const LAYOUT_SINGLE: &str = "single";

/// The layout record's text while a run clears the work folder for another layout: a layout no run has, so a clear cut
/// short is cleared again.
pub const LAYOUT_CHANGING: &str = "changing";

/// The most bytes of a warm record [`warm_record_hash`] judges: one past a hash, so a longer record is seen as not one.
pub const WARM_READ_LIMIT: u64 = SHA256_DIGITS as u64 + 1;

/// The hash a warm record holding `bytes` names: exactly [`SHA256_DIGITS`] lower-case hex digits and nothing else, a
/// line end included; `None` for anything else.
#[must_use]
pub fn warm_record_hash(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    is_lower_hex(text, SHA256_DIGITS).then(|| text.to_owned())
}

/// The layout record's text for a run of one repo (`leaf` none), or for the pair of the leaf and the siblings, the
/// siblings ordered without regard to ASCII case, one space before each.
#[must_use]
pub fn layout_text(leaf: Option<&str>, mut siblings: Vec<&str>) -> String {
    let Some(leaf) = leaf else {
        return LAYOUT_SINGLE.to_owned();
    };
    siblings.sort_by_key(|name| name.to_ascii_lowercase());
    format!("pair {leaf} {}", siblings.join(" "))
}

/// The layout record's text for a run of the boxes' `pair` ([`layout_text`]): one repo's for no pair, else the pair's
/// leaf and its siblings' names.
#[must_use]
pub fn layout_text_for(pair: Option<&Pair>) -> String {
    match pair {
        None => layout_text(None, Vec::new()),
        Some(pair) => layout_text(Some(pair.leaf()), pair.siblings().iter().map(PairSibling::name).collect()),
    }
}

/// Whether the layout record as `read` names another layout than `wanted`: a missing record is a single layout's, a
/// record is compared ignoring ASCII case, and one that cannot be read counts as another.
#[must_use]
pub fn names_another_layout(read: &io::Result<Option<String>>, wanted: &str) -> bool {
    match read {
        Ok(None) => !wanted.eq_ignore_ascii_case(LAYOUT_SINGLE),
        Ok(Some(text)) => !text.eq_ignore_ascii_case(wanted),
        // Counted as changed, so the run writes the record before any clear: one that is not a plain file cannot be
        // written either, and refuses the run `wanted` there with nothing cleared; one that can, such as one that is
        // not UTF-8, is cleared as after a clear that did not finish.
        Err(_) => true,
    }
}

/// Whether the layout record as `read` lets the preflight ready the work folder's single tree: missing, or saying a
/// single layout; a record that says a pair's layout or a clear in progress, or that cannot be read, is not.
#[must_use]
pub fn readies_single(read: &io::Result<Option<String>>) -> bool {
    match read {
        Ok(None) => true,
        Ok(Some(text)) => text.eq_ignore_ascii_case(LAYOUT_SINGLE),
        Err(_) => false,
    }
}

/// The path rules a payload is read under, those of the box that reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathForm {
    /// A Windows box: a path is absolute on a drive ([`is_drive_path`]), two paths are compared as full paths without
    /// regard to case, a path is joined with `\` and a job name starts `Local\`.
    Windows,
    /// A Unix box: a path is absolute in its one spelling ([`is_unix_path`]), two paths are compared byte for byte, a
    /// path is joined with `/` and a job name has no `Local\`.
    Unix,
}

impl PathForm {
    /// The separator a path of this form is joined with.
    fn separator(self) -> char {
        match self {
            PathForm::Windows => '\\',
            PathForm::Unix => '/',
        }
    }

    /// What a run's job name starts with before its key.
    fn job_prefix(self) -> &'static str {
        match self {
            PathForm::Windows => r"Local\gate-remote-",
            PathForm::Unix => "gate-remote-",
        }
    }
}

/// The decoded JSON object, and the path rules it is read under.
pub struct Payload {
    object: Map<String, Value>,
    form: PathForm,
}

/// The key naming the variables a run's commands get set to a chosen engine install: the Unreal Engine install's root,
/// or the Blender install's `blender.exe`.
const ENGINE_ENV: &str = "EngineEnv";

/// The install a repo's toolchain manifest `[env]` name, and an [`ENGINE_ENV`] entry, points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineKind {
    /// The chosen Unreal Engine install's root folder.
    Unreal,
    /// The chosen Blender install's program.
    Blender,
}

impl EngineKind {
    /// The text the manifest and the payload spell the kind with: `"unreal"` or `"blender"`.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Self::Unreal => "unreal",
            Self::Blender => "blender",
        }
    }

    /// The kind `text` spells ([`EngineKind::text`]), compared exactly; `None` for any other text.
    #[must_use]
    pub fn from_text(text: &str) -> Option<Self> {
        [Self::Unreal, Self::Blender].into_iter().find(|kind| kind.text() == text)
    }
}

/// The prefix of the names git reads, none of which a manifest `[env]` may set, compared without regard to ASCII case.
const GIT_NAME_PREFIX: &str = "GIT_";

/// Whether `name` cannot be a name a repo's toolchain manifest `[env]` sets, as the PC reads the manifest and the box
/// reads `EngineEnv`: a name that is not an ASCII letter or `_` followed by ASCII letters, digits and `_`, a name
/// starting with `GIT_` in any ASCII case, `TMPDIR` in any ASCII case, which a macOS box sets to the run's own temp
/// folder, and a name `--env` refuses ([`env_refusal`]).
#[must_use]
pub fn engine_env_name_refused(name: &str) -> bool {
    let mut bytes = name.bytes();
    let well_formed = bytes.next().is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    let git = name
        .get(..GIT_NAME_PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(GIT_NAME_PREFIX));
    !well_formed || git || name.eq_ignore_ascii_case("TMPDIR") || env_refusal(name, "").is_some()
}

/// A macOS builder's cross build, the payload's `CrossBuild`: a second build the box runs after a passing command, whose
/// outputs for `rid` it brings back at the paths a native Windows build writes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrossBuild {
    /// The runtime identifier the cross build writes its outputs for, the folder the box's output path map takes out.
    pub rid: String,
    /// The cross build's words, its program first.
    pub words: Vec<String>,
}

impl Payload {
    /// Decodes the payload word, its paths to be read under `form`; else the usage line saying why it cannot be read.
    pub fn decode(word: &str, form: PathForm) -> Result<Payload, String> {
        object(word)
            .map(|object| Payload { object, form })
            .map_err(|reason| format!("gate: box payload is not base64 JSON: {reason}"))
    }

    /// The text of `key`; else the usage line saying the payload lacks it. A key that is absent, empty or not a string
    /// is lacking.
    pub fn text(&self, key: &str) -> Result<&str, String> {
        self.object
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| format!("gate: box payload lacks {key}"))
    }

    /// The path of `key`: under [`PathForm::Windows`] absolute on a drive (`X:\…` or `X:/…`), with no character below
    /// U+0020; under [`PathForm::Unix`] as [`is_unix_path`] says. Else the usage line saying why, the value shown with
    /// its control characters escaped. A relative, UNC or `\\?\` path, or one that starts with `-`, is refused, so no
    /// such value reaches git as a path or an option.
    pub fn path(&self, key: &str) -> Result<&str, String> {
        let value = self.text(key)?;
        match self.form {
            PathForm::Windows if is_drive_path(value) => Ok(value),
            PathForm::Windows => Err(format!("gate: box payload {key} is not an absolute path on a drive: {value:?}")),
            PathForm::Unix if is_unix_path(value) => Ok(value),
            PathForm::Unix => Err(format!("gate: box payload {key} is not an absolute path: {value:?}")),
        }
    }

    /// The words of `key`, a list of texts; else the usage line saying the payload lacks it (absent or empty) or that
    /// it is not a list of texts.
    pub fn words(&self, key: &str) -> Result<Vec<String>, String> {
        let not_words = || format!("gate: box payload {key} is not a list of texts");
        let list = match self.object.get(key) {
            None | Some(Value::Null) => return Err(format!("gate: box payload lacks {key}")),
            Some(value) => value.as_array().ok_or_else(not_words)?,
        };
        if list.is_empty() {
            return Err(format!("gate: box payload lacks {key}"));
        }
        list.iter().map(|word| word.as_str().map(str::to_owned).ok_or_else(not_words)).collect()
    }

    /// The texts of `key`, a list of them, none when the key is absent or null; else the usage line saying it is not a
    /// list of texts.
    pub fn texts(&self, key: &str) -> Result<Vec<String>, String> {
        let not_texts = || format!("gate: box payload {key} is not a list of texts");
        match self.object.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(value) => value
                .as_array()
                .ok_or_else(not_texts)?
                .iter()
                .map(|text| text.as_str().map(str::to_owned).ok_or_else(not_texts))
                .collect(),
        }
    }

    /// The text of `key`, empty when the key is absent or null; else the usage line saying it is not a text.
    pub fn optional_text(&self, key: &str) -> Result<&str, String> {
        match self.object.get(key) {
            None | Some(Value::Null) => Ok(""),
            Some(value) => value.as_str().ok_or_else(|| format!("gate: box payload {key} is not a text")),
        }
    }

    /// The name and text of each entry of the object at `key`, none when the key is absent or null; else the usage
    /// line saying it is not an object of texts.
    pub fn pairs(&self, key: &str) -> Result<Vec<(String, String)>, String> {
        let Some(object) = self.object_at(key)? else {
            return Ok(Vec::new());
        };
        object
            .iter()
            .map(|(name, value)| {
                value
                    .as_str()
                    .map(|text| (name.clone(), text.to_owned()))
                    .ok_or_else(|| not_an_object(key))
            })
            .collect()
    }

    /// How many entries the object at `key` holds and how many bytes its names and values take together, counted over
    /// the object `serde_json` parsed (`serde_json` has already built it, and the 16 MiB request line limit bounds it)
    /// so [`Payload::pairs`] need not copy an object over the box's cap; `None` when the key is absent or null. Else the
    /// usage line saying it is not an object of texts.
    pub fn pair_size(&self, key: &str) -> Result<Option<(usize, usize)>, String> {
        let Some(object) = self.object_at(key)? else {
            return Ok(None);
        };
        let bytes = object.iter().map(|(name, value)| name.len() + value.as_str().map_or(0, str::len)).sum();
        Ok(Some((object.len(), bytes)))
    }

    /// The object at `key`, none when the key is absent or null; else the usage line saying it is not an object of texts.
    fn object_at(&self, key: &str) -> Result<Option<&Map<String, Value>>, String> {
        match self.object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Object(object)) => Ok(Some(object)),
            Some(_) => Err(not_an_object(key)),
        }
    }

    /// The run's output globs, `Outputs`: a list of non-empty texts holding no `[` or `]`, as the routing file allows
    /// them; none when the key is absent or null. Else the usage line, a glob shown with its control characters escaped.
    pub fn output_globs(&self) -> Result<Vec<String>, String> {
        self.globs_at("Outputs")
    }

    /// The run's failure output globs, `FailureOutputs`, which a failed run brings back beside its test reports: read as
    /// [`Payload::output_globs`] reads `Outputs`; none when the key is absent or null. Else the usage line.
    pub fn failure_output_globs(&self) -> Result<Vec<String>, String> {
        self.globs_at("FailureOutputs")
    }

    /// The folders below the main repo's tree whose files the clear after an interrupted command leaves alone,
    /// `SpareFolders`, as the repo's `.gate/spare.toml` names them: read as [`Payload::output_globs`] reads `Outputs`;
    /// none when the key is absent or null. Else the usage line.
    pub fn spare_folders(&self) -> Result<Vec<String>, String> {
        self.globs_at("SpareFolders")
    }

    /// The globs at `key`: a list of non-empty texts holding no `[` or `]`; none when the key is absent or null. Else
    /// the usage line naming `key`, a glob shown with its control characters escaped.
    fn globs_at(&self, key: &str) -> Result<Vec<String>, String> {
        let not_globs = || format!("gate: box payload {key} is not a list of texts");
        let list = match self.object.get(key) {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(value) => value.as_array().ok_or_else(not_globs)?,
        };
        list.iter()
            .map(|glob| match glob.as_str() {
                None => Err(not_globs()),
                Some("") => Err(format!("gate: box payload {key} holds an empty glob")),
                Some(glob) if glob.contains(['[', ']']) => Err(format!("gate: box payload {key} glob '{}' holds '[' or ']'", escaped(glob))),
                Some(glob) => Ok(glob.to_owned()),
            })
            .collect()
    }

    /// Whether `OutputsFull` is set, as the client sets it when the PC's last outputs step did not complete; false when
    /// the key is absent or null. Else the usage line saying it is not true or false.
    pub fn outputs_full(&self) -> Result<bool, String> {
        match self.object.get("OutputsFull") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(full)) => Ok(*full),
            Some(_) => Err("gate: box payload OutputsFull is not true or false".to_owned()),
        }
    }

    /// Whether `OutputsWritten` is set, as the client sets it for a run that brings back only the outputs its own command
    /// created or changed; false when the key is absent or null. Else the usage line saying it is not true or false.
    pub fn outputs_written(&self) -> Result<bool, String> {
        match self.object.get("OutputsWritten") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(written)) => Ok(*written),
            Some(_) => Err("gate: box payload OutputsWritten is not true or false".to_owned()),
        }
    }

    /// The run's cross build, `CrossBuild`: an object whose `Rid` is a non-empty text of ASCII letters, digits, `-` and
    /// `.`, not starting with `.`, and whose `Words` are a non-empty list of non-empty texts, its program first, in a
    /// payload that asks for `Outputs` globs; `None` when the key is absent or null. Else the usage line, a `Rid` shown
    /// with its control characters escaped.
    pub fn cross_build(&self) -> Result<Option<CrossBuild>, String> {
        let object = match self.object.get("CrossBuild") {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::Object(object)) => object,
            Some(_) => return Err("gate: box payload CrossBuild is not an object".to_owned()),
        };
        let rid = match object.get("Rid") {
            None | Some(Value::Null) => return Err("gate: box payload CrossBuild lacks Rid".to_owned()),
            Some(Value::String(rid)) if rid.is_empty() => return Err("gate: box payload CrossBuild lacks Rid".to_owned()),
            Some(Value::String(rid)) => rid,
            Some(_) => return Err("gate: box payload CrossBuild Rid is not a text".to_owned()),
        };
        if !rid.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.') {
            return Err(format!(
                "gate: box payload CrossBuild Rid '{}' holds a character other than a letter, a digit, '-' or '.'",
                escaped(rid)
            ));
        }
        // `.`, `..` or a hidden name would map a folder that is no runtime identifier's.
        if rid.starts_with('.') {
            return Err(format!("gate: box payload CrossBuild Rid '{rid}' is not a runtime identifier"));
        }
        let not_words = || "gate: box payload CrossBuild Words is not a list of texts".to_owned();
        let list = match object.get("Words") {
            None | Some(Value::Null) => return Err("gate: box payload CrossBuild lacks Words".to_owned()),
            Some(value) => value.as_array().ok_or_else(not_words)?,
        };
        if list.is_empty() {
            return Err("gate: box payload CrossBuild lacks Words".to_owned());
        }
        let words = list
            .iter()
            .map(|word| match word.as_str() {
                None => Err(not_words()),
                Some("") => Err("gate: box payload CrossBuild Words holds an empty word".to_owned()),
                Some(word) => Ok(word.to_owned()),
            })
            .collect::<Result<Vec<String>, String>>()?;
        // A cross build exists only to feed the outputs brought back: one without them is a payload built wrong.
        if self.output_globs()?.is_empty() {
            return Err("gate: box payload CrossBuild needs Outputs".to_owned());
        }
        Ok(Some(CrossBuild { rid: rid.clone(), words }))
    }

    /// The words after `dotnet` of the restore the box runs before the command, `PreRestore`: a non-empty list of
    /// non-empty texts, `restore` and its target first, which the box hands its own `dotnet`; `None` when the key is
    /// absent or null.
    ///
    /// # Errors
    ///
    /// The usage line, for a value that is no list, an empty list, or a list holding a non-text or an empty text.
    pub fn pre_restore(&self) -> Result<Option<Vec<String>>, String> {
        let usage = || "gate: box payload PreRestore must be a non-empty list of non-empty texts".to_owned();
        let list = match self.object.get("PreRestore") {
            None | Some(Value::Null) => return Ok(None),
            Some(value) => value.as_array().filter(|list| !list.is_empty()).ok_or_else(usage)?,
        };
        list.iter()
            .map(|word| word.as_str().filter(|word| !word.is_empty()).map(str::to_owned).ok_or_else(usage))
            .collect::<Result<Vec<String>, String>>()
            .map(Some)
    }

    /// The run's outputs `Nonce`: 32 lower-case hex digits, as the client draws it; else the usage line, the value
    /// shown with its control characters escaped.
    pub fn nonce(&self) -> Result<&str, String> {
        let nonce = self.text("Nonce")?;
        if is_lower_hex(nonce, OUTPUTS_NONCE_DIGITS) {
            Ok(nonce)
        } else {
            Err(format!("gate: box payload Nonce is not 32 lower-case hex digits: {}", escaped(nonce)))
        }
    }

    /// The run's ceiling, `Timeout`: whole seconds from 1 to 2147483647, the load-adjusted time the box gives the
    /// command; `None` when the key is absent or null, a run with no ceiling on the box. Else the usage line.
    pub fn timeout(&self) -> Result<Option<u64>, String> {
        match self.object.get("Timeout") {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .filter(|seconds| (1..=MAX_WHOLE_NUMBER).contains(seconds))
                .map(Some)
                .ok_or_else(|| "gate: box payload Timeout is not a whole number of seconds".to_owned()),
        }
    }

    /// How long an `outputs` call waits for the run that packs its archive to end, [`CUT_WAIT_KEY`]: whole milliseconds
    /// from 1, held to [`CUT_WAIT_CAP_MS`]; `None` when the key is absent or null, a call that does not wait. Else the
    /// usage line.
    pub fn cut_wait(&self) -> Result<Option<Duration>, String> {
        match self.object.get(CUT_WAIT_KEY) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .filter(|ms| *ms >= 1)
                .map(|ms| Some(Duration::from_millis(ms.min(CUT_WAIT_CAP_MS))))
                .ok_or_else(|| format!("gate: box payload {CUT_WAIT_KEY} is not a whole number of milliseconds")),
        }
    }

    /// Whether the run asks for the builder's desktop, `Desktop`: true or false, false when the key is absent or null;
    /// else the usage line saying it is not true or false.
    pub fn desktop(&self) -> Result<bool, String> {
        match self.object.get("Desktop") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(desktop)) => Ok(*desktop),
            Some(_) => Err("gate: box payload Desktop is not true or false".to_owned()),
        }
    }

    /// Whether the run is a commit's pre-commit hook stage, `CommitStage`: true or false, false when the key is absent
    /// or null; else the usage line saying it is not true or false.
    pub fn commit_stage(&self) -> Result<bool, String> {
        match self.object.get("CommitStage") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(commit_stage)) => Ok(*commit_stage),
            Some(_) => Err("gate: box payload CommitStage is not true or false".to_owned()),
        }
    }

    /// The PC's `HEAD` commit of a commit stage's run, its `Head`, a 40-hex commit sha; `None` on a run that is not a
    /// commit stage ([`Payload::commit_stage`]), whatever its `Head` says. Else the usage line: `CommitStage` that is not
    /// true or false, a commit stage without `Head`, or a `Head` that is not a commit sha.
    pub fn commit_stage_head(&self) -> Result<Option<&str>, String> {
        if !self.commit_stage()? {
            return Ok(None);
        }
        match self.object.get("Head") {
            None | Some(Value::Null) => Err("gate: box payload CommitStage needs Head".to_owned()),
            head => commit(head).map(Some).map_err(|shown| not_a_snapshot("Head", &shown)),
        }
    }

    /// Whether the desktop run is a session run, `DesktopSession`, which needs only the builder's console session and
    /// takes no desktop lock: true or false, false when the key is absent or null; else the usage line saying it is not
    /// true or false. A true one without `Desktop: true` is the usage line saying it needs `Desktop`, and so is a
    /// `Desktop` that is not true or false.
    pub fn desktop_session(&self) -> Result<bool, String> {
        let session = match self.object.get("DesktopSession") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(session)) => *session,
            Some(_) => return Err("gate: box payload DesktopSession is not true or false".to_owned()),
        };
        if session && self.desktop() != Ok(true) {
            return Err("gate: box payload DesktopSession needs Desktop".to_owned());
        }
        Ok(session)
    }

    /// Whether the session run takes a desktop of its own that no one sees, `DesktopHidden`: true or false, false when
    /// the key is absent or null; else the usage line saying it is not true or false. A true one without
    /// `DesktopSession: true` is the usage line saying it needs `DesktopSession`, and a `DesktopSession` the box refuses
    /// ([`Payload::desktop_session`]) is refused as that says.
    pub fn desktop_hidden(&self) -> Result<bool, String> {
        let hidden = match self.object.get("DesktopHidden") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(hidden)) => *hidden,
            Some(_) => return Err("gate: box payload DesktopHidden is not true or false".to_owned()),
        };
        if hidden && !self.desktop_session()? {
            return Err("gate: box payload DesktopHidden needs DesktopSession".to_owned());
        }
        Ok(hidden)
    }

    /// The run's drain session id, `Session`: 1 to [`MOST_SESSION_CHARS`] ASCII letters, digits, `_` and `-`; `None`
    /// when the key is absent or null, as a PC older than the drain sends it. Else the usage line, the value shown with
    /// its control characters escaped.
    pub fn session(&self) -> Result<Option<&str>, String> {
        match self.object.get("Session") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(session)) if is_session_id(session) => Ok(Some(session)),
            Some(Value::String(session)) => Err(format!(
                "gate: box payload Session must be 1 to {MOST_SESSION_CHARS} letters, digits, _ and -: {}",
                escaped(session)
            )),
            Some(_) => Err("gate: box payload Session is not a text".to_owned()),
        }
    }

    /// The PC's host name, `Pc`, which the drain's session record keeps; `None` when the key is absent or null, as a PC
    /// older than the drain sends it. Else the usage line saying it is not a text.
    pub fn pc(&self) -> Result<Option<&str>, String> {
        self.text_or_none("Pc")
    }

    /// The run's repository, `Repo`, which the drain's session record keeps; `None` when the key is absent or null, as
    /// a PC older than the drain sends it. Else the usage line saying it is not a text.
    pub fn repo(&self) -> Result<Option<&str>, String> {
        self.text_or_none("Repo")
    }

    /// The text of `key`; `None` when the key is absent or null. Else the usage line saying it is not a text.
    fn text_or_none(&self, key: &str) -> Result<Option<&str>, String> {
        match self.object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(format!("gate: box payload {key} is not a text")),
        }
    }

    /// Whether a refused call takes no place in the drain's line, `NoTicket`: true or false, false when the key is
    /// absent or null; else the usage line saying it is not true or false.
    pub fn no_ticket(&self) -> Result<bool, String> {
        match self.object.get("NoTicket") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(no_ticket)) => Ok(*no_ticket),
            Some(_) => Err("gate: box payload NoTicket is not true or false".to_owned()),
        }
    }

    /// What `gate box drain` is asked to do, `Action`: `raise`, `status` or `lift`; else the usage line saying the
    /// payload lacks it or naming the value, its control characters escaped.
    pub fn drain_action(&self) -> Result<DrainAction, String> {
        match self.text("Action")? {
            "raise" => Ok(DrainAction::Raise),
            "status" => Ok(DrainAction::Status),
            "lift" => Ok(DrainAction::Lift),
            other => Err(format!("gate: box payload Action must be raise, status or lift: {}", escaped(other))),
        }
    }

    /// Whether the call is of a critical run, which takes the whole builder to measure on it, `Critical`: true or false,
    /// false when the key is absent or null; else the usage line saying it is not true or false.
    pub fn critical(&self) -> Result<bool, String> {
        match self.object.get("Critical") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(critical)) => Ok(*critical),
            Some(_) => Err("gate: box payload Critical is not true or false".to_owned()),
        }
    }

    /// The run's `DesktopWait`: whole seconds from 1 to 2147483647, how long the box may wait for the builder's
    /// desktop; `None` when the key is absent or null. Else the usage line.
    pub fn desktop_wait(&self) -> Result<Option<u64>, String> {
        match self.object.get("DesktopWait") {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .filter(|seconds| (1..=MAX_WHOLE_NUMBER).contains(seconds))
                .map(Some)
                .ok_or_else(|| "gate: box payload DesktopWait is not a whole number of seconds".to_owned()),
        }
    }

    /// The builder-wide lock the run holds while its command runs, `RunLock`, a lock name ([`is_lock_name`], the rule
    /// `--lock` parses by); `None` when the key is absent or null. Else the usage line: a value that is not a text, a
    /// text that is not a lock name, shown with its control characters escaped, a lock without its `RunLockWait`, or a
    /// `RunLockWait` the box refuses ([`Payload::run_lock_wait`]).
    pub fn run_lock(&self) -> Result<Option<&str>, String> {
        let Some(name) = self.text_or_none("RunLock")? else {
            return Ok(None);
        };
        if !is_lock_name(name) {
            return Err(format!("gate: box payload RunLock is not a lock name: {}", escaped(name)));
        }
        if self.run_lock_wait()?.is_none() {
            return Err("gate: box payload RunLock comes with RunLockWait".to_owned());
        }
        Ok(Some(name))
    }

    /// The run's `RunLockWait`: whole seconds from 1 to 2147483647, how long the box may wait for the run's lock
    /// ([`Payload::run_lock`]); `None` when the key is absent or null. Else the usage line.
    pub fn run_lock_wait(&self) -> Result<Option<u64>, String> {
        match self.object.get("RunLockWait") {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .filter(|seconds| (1..=MAX_WHOLE_NUMBER).contains(seconds))
                .map(Some)
                .ok_or_else(|| "gate: box payload RunLockWait is not a whole number of seconds".to_owned()),
        }
    }

    /// The run's `InputsDigest`, the SHA-256 of the inputs manifest line the client sent the work folder's inputs
    /// with: 64 lower-case hex digits; `None` when the key is absent or null. Else the usage line, the value shown with
    /// its control characters escaped.
    pub fn inputs_digest(&self) -> Result<Option<&str>, String> {
        self.digest("InputsDigest")
    }

    /// The run's `SentDigest`, the SHA-256 of the manifest line of the PC's build the client sent the work folder,
    /// without its newline: 64 lower-case hex digits; `None` when the key is absent or null. Else the usage line, as
    /// [`Payload::inputs_digest`] gives it.
    pub fn sent_digest(&self) -> Result<Option<&str>, String> {
        self.digest("SentDigest")
    }

    /// The run's `LfsDigest`, the SHA-256 of the LFS manifest line of the objects the snapshot's pointers name, without
    /// its newline: 64 lower-case hex digits; `None` when the key is absent or null. Else the usage line, as
    /// [`Payload::inputs_digest`] gives it.
    pub fn lfs_digest(&self) -> Result<Option<&str>, String> {
        self.digest("LfsDigest")
    }

    /// The SHA-256 under the key `key`: 64 lower-case hex digits; `None` when the key is absent or null. Else the usage
    /// line, the value shown with its control characters escaped.
    fn digest(&self, key: &str) -> Result<Option<&str>, String> {
        match self.object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(digest)) if is_lower_hex(digest, SHA256_DIGITS) => Ok(Some(digest)),
            Some(other) => Err(format!(
                "gate: box payload {key} is not 64 lower-case hex digits: {}",
                escaped(&other.as_str().map_or_else(|| other.to_string(), str::to_owned))
            )),
        }
    }

    /// The version of the builder's Godot install the run uses, `GodotVersion` ([`Payload::install_version`]).
    pub fn godot_version(&self) -> Result<Option<&str>, String> {
        self.install_version("GodotVersion")
    }

    /// The version of the builder's Unreal Engine install the run uses, `UnrealVersion` ([`Payload::install_version`]).
    pub fn unreal_version(&self) -> Result<Option<&str>, String> {
        self.install_version("UnrealVersion")
    }

    /// The version of the builder's Blender install the run uses, `BlenderVersion` ([`Payload::install_version`]).
    pub fn blender_version(&self) -> Result<Option<&str>, String> {
        self.install_version("BlenderVersion")
    }

    /// The version of an install of the builder the run uses, under the key `key`: a canonical `major.minor.patch`
    /// ([`is_canonical_version`]), as it is joined into an install's path; `None` when the key is absent or null. Else
    /// the usage line, the value shortened and shown with its control characters escaped.
    fn install_version(&self, key: &str) -> Result<Option<&str>, String> {
        match self.object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(version)) if is_canonical_version(version) => Ok(Some(version)),
            Some(other) => Err(format!(
                "gate: box payload {key} is not a version: '{}'",
                escaped(&shown_name(&other.as_str().map_or_else(|| other.to_string(), str::to_owned)))
            )),
        }
    }

    /// The names the run's commands get set to an engine install it uses, each with its kind, `EngineEnv`: an object of
    /// each name and `"unreal"` or `"blender"` ([`EngineKind`]), as the repo's toolchain manifest `[env]` names them;
    /// none when the key is absent or null. Else the usage line: not an object of texts, over the cap `Env` and
    /// `EngineEnv` share (`gate_args::MOST_ENV_NAMES`, `gate_args::MOST_ENV_BYTES`), a name the gate refuses
    /// ([`engine_env_name_refused`]), a value other than `"unreal"` or `"blender"`, or a name given twice in any ASCII
    /// case, the name shortened and escaped. The cap is counted over the raw objects before any pair is copied.
    pub fn engine_env(&self) -> Result<Vec<(String, EngineKind)>, String> {
        let (names, bytes) = self.pair_size(ENGINE_ENV)?.unwrap_or_default();
        let (env_names, env_bytes) = self.pair_size("Env")?.unwrap_or_default();
        if over_cap(names + env_names, bytes + env_bytes) {
            return Err(format!(
                "gate: box payload {ENGINE_ENV} is over its cap of {MOST_ENV_NAMES} names or {} KiB",
                MOST_ENV_BYTES / 1024
            ));
        }
        let pairs = self.pairs(ENGINE_ENV)?;
        let mut names: Vec<(String, EngineKind)> = Vec::with_capacity(pairs.len());
        for (name, value) in pairs {
            let shown = escaped(&shown_name(&name));
            if engine_env_name_refused(&name) {
                return Err(format!("gate: box payload {ENGINE_ENV} sets {shown}, a name the gate sets or refuses"));
            }
            let Some(kind) = EngineKind::from_text(&value) else {
                return Err(format!(
                    "gate: box payload {ENGINE_ENV} gives {shown} a value other than \"unreal\" or \"blender\": '{}'",
                    escaped(&shown_name(&value))
                ));
            };
            if names.iter().any(|(earlier, _)| earlier.eq_ignore_ascii_case(&name)) {
                return Err(format!("gate: box payload {ENGINE_ENV} names {shown} twice"));
            }
            names.push((name, kind));
        }
        Ok(names)
    }

    /// Whether the payload asks for outputs in any way: an `Outputs` or `FailureOutputs` glob, or `OutputsFull` or
    /// `OutputsWritten` true. Else the usage line of the first of them that cannot be read.
    fn asks_for_outputs(&self) -> Result<bool, String> {
        let globs = !self.output_globs()?.is_empty() || !self.failure_output_globs()?.is_empty();
        Ok(globs || self.outputs_full()? || self.outputs_written()?)
    }

    /// What the run runs ([`Commands`]): the one `Command` of a payload that sets no `WarmCommands`, else the warm-up's
    /// `WarmCommands` and its `WarmHash`, in a payload that sets no `Command`, asks for no outputs (no `Outputs` or
    /// `FailureOutputs` glob, neither `OutputsFull` nor `OutputsWritten` true), sets no `Env` or `PreRestore` and gives a
    /// `Timeout`. Else the usage line.
    pub fn commands(&self) -> Result<Commands<'_>, String> {
        if !self.sets("WarmCommands") {
            return Ok(Commands {
                words: vec![self.words("Command")?],
                warm_hash: None,
            });
        }
        if self.sets("Command") {
            return Err("gate: box payload sets both Command and WarmCommands".to_owned());
        }
        let words = self.warm_commands()?;
        let warm_hash = self.warm_hash()?;
        if self.asks_for_outputs()? {
            return Err("gate: box payload asks a warm-up for outputs".to_owned());
        }
        if self.sets("Env") {
            return Err("gate: box payload asks a warm-up for Env".to_owned());
        }
        if self.sets("PreRestore") {
            return Err("gate: box payload asks a warm-up for PreRestore".to_owned());
        }
        // The budget bounds the warm-up's commands, their wall time included, though not the layout, checkout and
        // restores before them; a warm-up never goes without one.
        if self.timeout()?.is_none() {
            return Err("gate: box payload lacks Timeout".to_owned());
        }
        Ok(Commands {
            words,
            warm_hash: Some(warm_hash),
        })
    }

    /// The warm-up's `WarmCommands`: a list of 1 to [`MOST_COMMANDS`] commands, each a non-empty list of non-empty
    /// texts; else the usage line.
    fn warm_commands(&self) -> Result<Vec<Vec<String>>, String> {
        let malformed =
            || format!("gate: box payload WarmCommands is not a list of 1 to {MOST_COMMANDS} commands, each a non-empty list of non-empty texts");
        let commands = self
            .object
            .get("WarmCommands")
            .and_then(Value::as_array)
            .filter(|commands| (1..=MOST_COMMANDS).contains(&commands.len()))
            .ok_or_else(malformed)?;
        commands
            .iter()
            .map(|command| {
                let words = command.as_array().filter(|words| !words.is_empty()).ok_or_else(malformed)?;
                words
                    .iter()
                    .map(|word| word.as_str().filter(|word| !word.is_empty()).map(str::to_owned).ok_or_else(malformed))
                    .collect()
            })
            .collect()
    }

    /// The warm-up's `WarmHash`, the SHA-256 of the warm-up file the commands come from: 64 lower-case hex digits.
    /// Else the usage line saying the payload lacks it (absent or null) or, the value shown with its control characters
    /// escaped, that it is not one.
    fn warm_hash(&self) -> Result<&str, String> {
        match self.object.get("WarmHash") {
            None | Some(Value::Null) => Err("gate: box payload lacks WarmHash".to_owned()),
            Some(Value::String(hash)) if is_lower_hex(hash, SHA256_DIGITS) => Ok(hash),
            Some(other) => Err(format!(
                "gate: box payload WarmHash is not 64 lower-case hex digits: {}",
                escaped(&other.as_str().map_or_else(|| other.to_string(), str::to_owned))
            )),
        }
    }

    /// Whether the payload sets `key` to anything but null.
    #[must_use]
    pub fn sets(&self, key: &str) -> bool {
        !matches!(self.object.get(key), None | Some(Value::Null))
    }

    /// The run's `Snapshot`: the payload's commit, exactly 40 lowercase hex digits, as the client sends it; else the
    /// line saying it is not one. This is PowerShell's `-cmatch '^[0-9a-f]{40}$'` without .NET's allowance for a
    /// trailing newline. A missing key and a JSON null are shown as the empty string, any other non-string value as its
    /// compact JSON text, each with its control characters escaped, so a value cannot break or forge the line.
    pub fn snapshot(&self) -> Result<&str, String> {
        commit(self.object.get("Snapshot")).map_err(|shown| not_a_snapshot("Snapshot", &shown))
    }
}

/// What a run runs, as [`Payload::commands`] reads it.
pub struct Commands<'a> {
    /// Each command's words, its program first: the one command of a run, or each of a warm-up's in order.
    pub words: Vec<Vec<String>>,
    /// The warm-up file's hash the box records once every command passed; `None` for a run.
    pub warm_hash: Option<&'a str>,
}

/// A sibling pair as the box lays it out: the main checkout's folder name, `Leaf`, and each sibling with the bare
/// repository its snapshot is pushed to.
pub struct Pair {
    leaf: String,
    siblings: Vec<PairSibling>,
}

impl Pair {
    /// The main checkout's folder name.
    #[must_use]
    pub fn leaf(&self) -> &str {
        &self.leaf
    }

    /// The siblings, in the payload's order.
    #[must_use]
    pub fn siblings(&self) -> &[PairSibling] {
        &self.siblings
    }

    /// The trees of the pair's layout below the work folder, by folder name: the main checkout's, then each sibling's in
    /// the payload's order. The one list every step of the box that lays out, holds or reads the pair's trees takes, so
    /// a record's tree prefixes are compared against the same names everywhere.
    #[must_use]
    pub fn trees(&self) -> Vec<&str> {
        std::iter::once(self.leaf()).chain(self.siblings.iter().map(PairSibling::name)).collect()
    }
}

/// Why the box refuses a run's `Pair`: the usage line, and the sibling it names when one sibling alone is refused.
#[derive(Debug)]
pub struct PairRefused {
    pub line: String,
    pub sibling: Option<String>,
}

impl From<String> for PairRefused {
    fn from(line: String) -> PairRefused {
        PairRefused { line, sibling: None }
    }
}

/// One sibling of a [`Pair`]: its folder name and its bare repository, `{root}\{repo_name(name)}.git` beside the main's,
/// derived on the box and never read from the payload.
pub struct PairSibling {
    name: String,
    bare: String,
}

impl PairSibling {
    /// The sibling's folder name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The sibling's bare repository on the box.
    #[must_use]
    pub fn bare(&self) -> &str {
        &self.bare
    }
}

/// The sibling pair checks: the names the box lays out, the key they share and the bare repositories beside `Work`.
impl Payload {
    /// The run's sibling `Pair`, `{"Leaf": "<name>", "Siblings": ["<name>", …]}`; `None` when the key is absent or null,
    /// a run of one repo. Else the usage line: a name the box cannot lay out ([`is_layout_name`]), no sibling or more
    /// than [`MOST_SIBLINGS`], two names (the leaf included) equal ignoring ASCII case, a `Key` that is not the leaf's
    /// (`<repo_name(leaf)>-<8 hex>`), a `Bare` that is not `<root>\<name>.git` for the work folder `<root>\work\<key>`
    /// (`/` for `\` under [`PathForm::Unix`]), or two bare repositories (the main's and each sibling's
    /// `<repo_name(name)>.git`) equal ignoring ASCII case.
    pub fn pair(&self) -> Result<Option<Pair>, String> {
        self.laid_out().map_err(|refused| refused.line)
    }

    /// The run's sibling `Pair` as [`Payload::pair`] reads it; else its usage line and, when it refuses one sibling's
    /// bare repository, that sibling's name.
    pub fn laid_out(&self) -> Result<Option<Pair>, PairRefused> {
        let (leaf, names) = match self.object.get("Pair") {
            None | Some(Value::Null) => return Ok(None),
            Some(value) => pair_names(value)?,
        };
        check_pair_names(&leaf, &names)?;
        let (key, work) = self.work_folder()?;
        if !is_key_of(key, &leaf) {
            return Err(format!("gate: box payload Key {key} is not the work-folder key of the Pair's Leaf {leaf}").into());
        }
        let bare = self.path("Bare")?;
        let separator = self.form.separator();
        let Some(root) = grandparent(work) else {
            return Err(format!(
                "gate: box payload Work must be <root>{separator}work{separator}<key> with a Pair: {}",
                escaped(work)
            )
            .into());
        };
        let Some(main_stem) = bare_stem(bare, root, self.form) else {
            return Err(format!(
                "gate: box payload Bare must be {root}{separator}<name>.git with a Pair: {}",
                escaped(bare)
            )
            .into());
        };
        let mut stems = vec![main_stem.to_owned()];
        let mut siblings = Vec::with_capacity(names.len());
        for name in names {
            let stem = repo_name(&name);
            if stems.iter().any(|taken| taken.eq_ignore_ascii_case(&stem)) {
                return Err(PairRefused {
                    line: format!("gate: box payload Pair sibling {name} would share the bare repository {stem}.git"),
                    sibling: Some(name),
                });
            }
            siblings.push(PairSibling {
                bare: format!("{root}{separator}{stem}.git"),
                name,
            });
            stems.push(stem);
        }
        Ok(Some(Pair { leaf, siblings }))
    }

    /// The commit of each sibling of `pair`, in its order, from the run's `SiblingSnapshots`, an object whose names are
    /// exactly the siblings' and whose values are each 40 lowercase hex digits, as [`Payload::snapshot`] reads them;
    /// else the line saying why.
    pub fn sibling_snapshots(&self, pair: &Pair) -> Result<Vec<&str>, String> {
        let object = match self.object.get("SiblingSnapshots") {
            None | Some(Value::Null) => None,
            Some(Value::Object(object)) => Some(object),
            Some(_) => return Err("gate: box payload SiblingSnapshots is not an object".to_owned()),
        };
        // A pair has a sibling, so no SiblingSnapshots never names them all.
        let named =
            object.filter(|object| object.len() == pair.siblings.len() && pair.siblings.iter().all(|sibling| object.contains_key(&sibling.name)));
        let Some(object) = named else {
            let names: Vec<&str> = pair.siblings.iter().map(PairSibling::name).collect();
            return Err(format!(
                "gate: box payload SiblingSnapshots must name exactly the Pair's siblings: {}",
                names.join(", ")
            ));
        };
        pair.siblings
            .iter()
            .map(|sibling| commit(object.get(&sibling.name)).map_err(|shown| not_a_snapshot(&format!("SiblingSnapshots {}", sibling.name), &shown)))
            .collect()
    }

    /// The main repo's default branch from the run's `Base`: `None` when it is absent or null, else a plain branch name
    /// ([`is_branch_name`]); else the line saying why, the value shown as [`Payload::sibling_snapshots`] shows one.
    pub fn base(&self) -> Result<Option<&str>, String> {
        branch(self.object.get("Base")).map_err(|shown| format!("gate: box payload Base is not a branch name: {}", escaped(&shown)))
    }

    /// The default branch of each sibling of `pair`, in its order, from the run's `SiblingBases`, an object naming only
    /// siblings of the pair, each value a plain branch name ([`is_branch_name`]); a sibling it does not name, a null
    /// value, or no `SiblingBases` at all is `None`. Else the line saying why.
    pub fn sibling_bases(&self, pair: &Pair) -> Result<Vec<Option<&str>>, String> {
        let object = match self.object.get("SiblingBases") {
            None | Some(Value::Null) => return Ok(vec![None; pair.siblings.len()]),
            Some(Value::Object(object)) => object,
            Some(_) => return Err("gate: box payload SiblingBases is not an object".to_owned()),
        };
        if let Some(name) = object.keys().find(|name| !pair.siblings.iter().any(|sibling| &sibling.name == *name)) {
            return Err(format!(
                "gate: box payload SiblingBases names {}, which is not a sibling of the Pair",
                escaped(name)
            ));
        }
        pair.siblings
            .iter()
            .map(|sibling| {
                branch(object.get(&sibling.name)).map_err(|shown| {
                    format!(
                        "gate: box payload SiblingBases {} is not a branch name: {}",
                        sibling.name,
                        escaped(&shown)
                    )
                })
            })
            .collect()
    }

    /// The LFS digest of each sibling of `pair`, in its order, from the run's `SiblingLfsDigests`, an object naming only
    /// siblings of the pair that hold LFS pointers, each value 64 lower-case hex digits as [`Payload::lfs_digest`]
    /// reads one; a sibling it does not name, a null value, or no `SiblingLfsDigests` at all is `None`, and a run of one
    /// repo (`pair` `None`) that sends none has no sibling. Else the line saying why, a `SiblingLfsDigests` without a
    /// `Pair` among them.
    pub fn sibling_lfs_digests(&self, pair: Option<&Pair>) -> Result<Vec<Option<&str>>, String> {
        let value = match self.object.get("SiblingLfsDigests") {
            None | Some(Value::Null) => return Ok(vec![None; pair.map_or(0, |pair| pair.siblings.len())]),
            Some(value) => value,
        };
        let Some(pair) = pair else {
            return Err("gate: box payload SiblingLfsDigests needs a Pair".to_owned());
        };
        let Value::Object(object) = value else {
            return Err("gate: box payload SiblingLfsDigests is not an object".to_owned());
        };
        if let Some(name) = object.keys().find(|name| !pair.siblings.iter().any(|sibling| &sibling.name == *name)) {
            return Err(format!(
                "gate: box payload SiblingLfsDigests names {}, which is not a sibling of the Pair",
                escaped(name)
            ));
        }
        pair.siblings
            .iter()
            .map(|sibling| match object.get(&sibling.name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(digest)) if is_lower_hex(digest, SHA256_DIGITS) => Ok(Some(digest.as_str())),
                Some(other) => Err(format!(
                    "gate: box payload SiblingLfsDigests {} is not 64 lower-case hex digits: {}",
                    sibling.name,
                    escaped(&other.as_str().map_or_else(|| other.to_string(), str::to_owned))
                )),
            })
            .collect()
    }

    /// The bare repository, as the box derives it ([`PairSibling::bare`]), of the sibling of `pair` the payload's
    /// `LfsRepo` names, matched exactly; `None` when the key is absent or null, the main repo's store. Else the usage
    /// line: a value that is not a text, an `LfsRepo` without a `Pair`, or a name that is no sibling of the pair.
    pub fn lfs_repo(&self, pair: Option<&Pair>) -> Result<Option<String>, String> {
        if !self.sets("LfsRepo") {
            return Ok(None);
        }
        let name = self.optional_text("LfsRepo")?;
        let Some(pair) = pair else {
            return Err("gate: box payload LfsRepo needs a Pair".to_owned());
        };
        pair.siblings()
            .iter()
            .find(|sibling| sibling.name() == name)
            .map(|sibling| Some(sibling.bare().to_owned()))
            .ok_or_else(|| format!("gate: box payload LfsRepo {} is not a sibling of the pair", escaped(name)))
    }
}

/// The most bytes a default branch's name may hold.
const MAX_BRANCH_BYTES: usize = 200;
/// The ending git keeps for its lock files, which no branch name may end with, in any ASCII case, since a case-blind
/// file system takes `x.LOCK` for `x.lock`.
const LOCK_SUFFIX: &str = ".lock";

/// A default branch's name from `value`: `None` when it is absent or null, the name when it is a plain branch name
/// ([`is_branch_name`]); else the value as its refusal shows it, a string as itself and any other JSON as its text.
fn branch(value: Option<&Value>) -> Result<Option<&str>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if is_branch_name(text) => Ok(Some(text)),
        Some(Value::String(text)) => Err(text.clone()),
        Some(other) => Err(other.to_string()),
    }
}

/// Whether `name` is a plain branch name the box may put under `refs/remotes/origin/`, which the PC checks before it
/// sends one: 1 to [`MAX_BRANCH_BYTES`] bytes of ASCII letters, digits, `.`, `_`, `-` and `/`, not starting with `-`,
/// ending with neither `/` nor `.`, holding no `..`, and each `/`-separated component a plain one
/// ([`is_branch_component`]), as git's `check-ref-format` judges them.
#[must_use]
pub fn is_branch_name(name: &str) -> bool {
    (1..=MAX_BRANCH_BYTES).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/'))
        && !name.starts_with('-')
        && !name.ends_with(['/', '.'])
        && !name.contains("..")
        && name.split('/').all(is_branch_component)
}

/// Whether `component`, one `/`-separated part of a branch name, is a plain one: not empty, not starting with `.`, and
/// not ending with [`LOCK_SUFFIX`] in any ASCII case.
fn is_branch_component(component: &str) -> bool {
    !component.is_empty()
        && !component.starts_with('.')
        && !component
            .get(component.len().saturating_sub(LOCK_SUFFIX.len())..)
            .is_some_and(|end| end.eq_ignore_ascii_case(LOCK_SUFFIX))
}

/// The box path of every tree a run checks out in the work folder `work`: the main repo's, then each sibling's in the
/// order given. With no `pair`, `work` itself and no sibling; with the pair of the main checkout's folder name and the
/// siblings' folder names, `{work}\{leaf}` and `{work}\{name}` for each sibling, joined with `form`'s separator. The box
/// lays its trees out at these paths and the client rewrites recorded box paths from them, so the two never compute
/// them apart.
#[must_use]
pub fn trees(work: &str, pair: Option<(&str, &[&str])>, form: PathForm) -> (String, Vec<String>) {
    let Some((leaf, siblings)) = pair else {
        return (work.to_owned(), Vec::new());
    };
    let separator = form.separator();
    let tree = |name: &str| format!("{work}{separator}{name}");
    (tree(leaf), siblings.iter().map(|name| tree(name)).collect())
}

/// The leaf and the sibling names of the `Pair` value `value`; else the usage line saying it is not one.
fn pair_names(value: &Value) -> Result<(String, Vec<String>), String> {
    let not_a_pair = || "gate: box payload Pair is not an object of a Leaf text and a Siblings list of texts".to_owned();
    let object = value.as_object().ok_or_else(not_a_pair)?;
    let leaf = object.get("Leaf").and_then(Value::as_str).ok_or_else(not_a_pair)?;
    let names = object.get("Siblings").and_then(Value::as_array).ok_or_else(not_a_pair)?;
    let names = names
        .iter()
        .map(|name| name.as_str().map(str::to_owned).ok_or_else(not_a_pair))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((leaf.to_owned(), names))
}

/// Checks the pair's names: each one the box can lay out, 1 to [`MOST_SIBLINGS`] siblings, and no two, the leaf
/// included, equal ignoring ASCII case; else the usage line.
fn check_pair_names(leaf: &str, names: &[String]) -> Result<(), String> {
    if let Some(name) = std::iter::once(leaf)
        .chain(names.iter().map(String::as_str))
        .find(|name| !is_layout_name(name))
    {
        return Err(format!(
            "gate: box payload Pair name '{}' is not a folder name of letters, digits, '.', '_' and '-' not starting or ending \
             with a dot, not a device name",
            escaped(name)
        ));
    }
    if names.is_empty() {
        return Err("gate: box payload Pair names no sibling".to_owned());
    }
    if names.len() > MOST_SIBLINGS {
        return Err(format!("gate: box payload Pair names more than {MOST_SIBLINGS} siblings"));
    }
    for (index, name) in names.iter().enumerate() {
        let mut earlier = std::iter::once(leaf).chain(names[..index].iter().map(String::as_str));
        if let Some(earlier) = earlier.find(|earlier| earlier.eq_ignore_ascii_case(name)) {
            return Err(format!("gate: box payload Pair names {name} and {earlier}, equal ignoring case"));
        }
    }
    Ok(())
}

/// Whether `key` is the work-folder key of a root whose folder name is `leaf`: `<repo_name(leaf)>-<8 lower-case hex>`.
fn is_key_of(key: &str, leaf: &str) -> bool {
    let name = repo_name(leaf);
    key.strip_prefix(name.as_str())
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|digits| is_lower_hex(digits, KEY_HASH_DIGITS))
}

/// The stem of the bare repository `bare` when it is `<root>\<stem>.git`, `<stem>` one or more ASCII letters, digits,
/// `-` and `_`, its folder compared with `root` as `form` compares paths ([`same_path`]); else `None`.
#[must_use]
pub fn bare_stem<'a>(bare: &'a str, root: &str, form: PathForm) -> Option<&'a str> {
    let split = bare.rfind(['\\', '/'])?;
    let (folder, file) = (&bare[..split], &bare[split + 1..]);
    let dot = file.len().checked_sub(".git".len())?;
    let (stem, suffix) = (file.get(..dot)?, file.get(dot..)?);
    (suffix.eq_ignore_ascii_case(".git") && is_key(stem) && same_path(folder, root, form)).then_some(stem)
}

/// The commit `value` names: exactly 40 lowercase hex digits; else the value as a refusal line shows it, a missing key
/// and a JSON null as the empty string and any other non-string value as its compact JSON text.
fn commit(value: Option<&Value>) -> Result<&str, String> {
    match value {
        Some(Value::String(text)) if is_lower_hex(text, COMMIT_SHA_DIGITS) => Ok(text),
        Some(Value::String(text)) => Err(text.clone()),
        Some(Value::Null) | None => Err(String::new()),
        Some(other) => Err(other.to_string()),
    }
}

/// The client's work-folder checks: the key, the work folder named for it, and the run's job and files beside it.
impl Payload {
    /// The work-folder key: ASCII letters, digits, `-` and `_`, as the client builds it from the repo's name; else the
    /// usage line, the key shown with its control characters escaped.
    pub fn key(&self) -> Result<&str, String> {
        let key = self.text("Key")?;
        if is_key(key) { Ok(key) } else { Err(not_a_key(key)) }
    }

    /// The key and the work folder: `Work` an absolute path ([`Payload::path`]), with no trailing separator, whose last
    /// name is the key, without regard to ASCII case under [`PathForm::Windows`] and exactly under [`PathForm::Unix`];
    /// else the usage line.
    pub fn work_folder(&self) -> Result<(&str, &str), String> {
        let work = self.path("Work")?;
        if work.ends_with(['\\', '/']) {
            return Err(format!("gate: box payload Work must not end with a separator: {}", escaped(work)));
        }
        let key = self.key()?;
        let last = work.rsplit(['\\', '/']).next();
        let named = match self.form {
            PathForm::Windows => last.is_some_and(|last| last.eq_ignore_ascii_case(key)),
            PathForm::Unix => last == Some(key),
        };
        if named { Ok((key, work)) } else { Err(not_a_key(key)) }
    }

    /// The path of `key`, which must be `<work>.<extension>`, as the client builds the lock and the index; compared as
    /// the payload's form compares paths ([`same_path`]). Else the usage line.
    pub fn beside_work(&self, key: &str, work: &str, extension: &str) -> Result<&str, String> {
        let value = self.path(key)?;
        let expected = format!("{work}.{extension}");
        if same_path(value, &expected, self.form) {
            Ok(value)
        } else {
            Err(format!("gate: box payload {key} must be {expected}"))
        }
    }

    /// The `OutputFolder`, which must be `<root>\outputs` for the work folder `work`, `<root>\work\<key>` (`/` for `\`
    /// under [`PathForm::Unix`]), as the client builds it; compared as the payload's form compares paths
    /// ([`same_path`]). Else the usage line.
    pub fn output_folder(&self, work: &str) -> Result<&str, String> {
        let value = self.path("OutputFolder")?;
        let separator = self.form.separator();
        let Some(root) = grandparent(work) else {
            return Err(format!(
                "gate: box payload Work must be <root>{separator}work{separator}<key> to place OutputFolder: {}",
                escaped(work)
            ));
        };
        let expected = format!("{root}{separator}outputs");
        if same_path(value, &expected, self.form) {
            Ok(value)
        } else {
            Err(format!("gate: box payload OutputFolder must be {expected}"))
        }
    }

    /// The outputs archive's `Name`: `<key>-<nonce>.tar.zst` with the payload's own key and an outputs nonce, as the box
    /// names a run's archive; else the line refusing it, the name shown with its control characters escaped, or the
    /// usage line saying the payload lacks it. The outputs verb can so reach no file in `OutputFolder` but an archive of
    /// this work folder.
    pub fn archive_name(&self) -> Result<&str, String> {
        let key = self.key()?;
        let name = self.text("Name")?;
        if archive_key(name) == Some(key) {
            Ok(name)
        } else {
            Err(format!(
                "gate: remote outputs archive name '{}' is not an outputs archive of this work folder",
                escaped(name)
            ))
        }
    }

    /// The run's job name, `Local\gate-remote-<key>-<nonce>` (`gate-remote-<key>-<nonce>` under [`PathForm::Unix`]) with
    /// the payload's own key and a nonce of 12 hex digits, as the client names it; else the usage line. A stop can so
    /// reach no job but a run's of this work folder.
    pub fn job(&self, key: &str) -> Result<&str, String> {
        let job = self.text("Job")?;
        if is_job_name(job, key, self.form) {
            Ok(job)
        } else {
            Err(format!("gate: box payload Job is not this work folder's job name: {}", escaped(job)))
        }
    }
}

/// The payload key an `outputs` call after a cut run sets to ask the box to wait, in milliseconds, for the run that
/// packs its archive to end before it answers ([`Payload::cut_wait`]).
pub const CUT_WAIT_KEY: &str = "CutWaitMs";
/// The most an `outputs` call's [`CUT_WAIT_KEY`] wait lasts on the box, in milliseconds: two minutes.
pub const CUT_WAIT_CAP_MS: u64 = 120_000;

/// The first port of the range a builder's data channel listens in.
pub const CHANNEL_FIRST_PORT: u16 = 47100;
/// The last port of the range a builder's data channel listens in.
pub const CHANNEL_LAST_PORT: u16 = 47131;

/// The bytes of a data channel's proof, as the payload carries it in [`PROOF_DIGITS`] hex digits.
pub const PROOF_BYTES: usize = 16;
/// The hex digits of a data channel's proof in the payload.
const PROOF_DIGITS: usize = 2 * PROOF_BYTES;

/// One side's proof of a data channel: 128 bits the PC drew for one attempt. It is a secret, so its `Debug` shows no
/// byte of it and it has no `Display`.
pub struct Proof([u8; PROOF_BYTES]);

impl Proof {
    /// The proof of the 16 bytes `bytes`.
    #[must_use]
    pub fn new(bytes: [u8; PROOF_BYTES]) -> Proof {
        Proof(bytes)
    }

    /// The proof's bytes, as they go on the channel.
    #[must_use]
    pub fn bytes(&self) -> &[u8; PROOF_BYTES] {
        &self.0
    }

    /// Whether `other` is this proof: the same length and every byte the same, compared by a fold over all of them.
    #[must_use]
    pub fn matches(&self, other: &[u8]) -> bool {
        let differs = self.0.iter().zip(other).fold(0_u8, |differs, (mine, theirs)| differs | (mine ^ theirs));
        other.len() == PROOF_BYTES && differs == 0
    }
}

impl std::fmt::Debug for Proof {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Proof(..)")
    }
}

/// A request's data channel, the payload's `Channel`: the builder's address the box listens on, the PC's address the
/// box takes a connection from, and the two proofs, the box's sent first and the PC's checked.
#[derive(Debug)]
pub struct Channel {
    /// The builder's address the box binds.
    pub address: std::net::Ipv4Addr,
    /// The PC's address, the only peer the box serves.
    pub peer: std::net::Ipv4Addr,
    /// The proof the box sends first.
    pub box_proof: Proof,
    /// The proof the PC must send back.
    pub pc_proof: Proof,
}

/// The bytes of a SHA-256 digest, as the payload carries it in [`SHA256_DIGITS`] hex digits.
pub const SHA256_BYTES: usize = 32;

/// A put's data channel, the payload's `Channel` with what the PC declares it sends over it: the archive's byte count,
/// `Length`, and its SHA-256, `Sha256`. Neither comes from the channel itself.
#[derive(Debug)]
pub struct PutChannel {
    /// The channel's addresses and proofs.
    pub channel: Channel,
    /// The bytes of the archive the PC sends.
    pub length: u64,
    /// The SHA-256 of those bytes.
    pub sha256: [u8; SHA256_BYTES],
}

/// The line the box says on stderr once its data channel listens on `port` for the call whose payload carries `nonce`:
/// `gate-remote-channel: <nonce> <port>`. Nothing secret is in it.
#[must_use]
pub fn channel_line(nonce: &str, port: u16) -> String {
    format!("{}{port}", channel_prefix(nonce))
}

/// What the box's data channel line for the call whose payload carries `nonce` says before its port
/// ([`channel_line`]).
#[must_use]
pub fn channel_prefix(nonce: &str) -> String {
    format!("gate-remote-channel: {nonce} ")
}

/// The line the box says after its `channel` refusal tag ([`Refusal::Channel`]), for `why`, which never holds a proof.
#[must_use]
pub fn channel_not_completed_line(why: &str) -> String {
    format!("gate: data channel not completed: {why}")
}

/// The line the box says on stderr once the PC acknowledged the `bytes` it sent over the data channel, whose SHA-256 is
/// `sha256` in lower-case hex.
#[must_use]
pub fn channel_sent_line(bytes: u64, sha256: &str) -> String {
    format!("gate: data channel sent {bytes} bytes sha256 {sha256}")
}

impl Payload {
    /// The request's data channel, `Channel`; `None` when the key is absent or null, a request over ssh alone. Else the
    /// usage line naming the field: an object whose `Address` is an IPv4 address that is not `0.0.0.0` and, in a build
    /// without the `test-seams` feature, not loopback; whose `Peer` is an IPv4 address; and whose `BoxProof` and
    /// `PcProof` are each [`PROOF_DIGITS`] lower-case hex digits. A line refusing a proof never shows it.
    pub fn channel(&self) -> Result<Option<Channel>, String> {
        self.channel_object()?.map(channel_of).transpose()
    }

    /// A put's data channel: the request's `Channel` as [`Payload::channel`] reads it, which must also carry the
    /// archive's `Length`, a whole number of bytes, and its `Sha256`, [`SHA256_DIGITS`] lower-case hex digits; `None`
    /// when the key is absent or null. Else the usage line naming the field, which never shows a proof.
    pub fn put_channel(&self) -> Result<Option<PutChannel>, String> {
        let Some(object) = self.channel_object()? else {
            return Ok(None);
        };
        Ok(Some(PutChannel {
            channel: channel_of(object)?,
            length: channel_length(object)?,
            sha256: channel_sha256(object)?,
        }))
    }

    /// The request's `Channel` object; `None` when the key is absent or null, else the usage line saying it is not an
    /// object.
    fn channel_object(&self) -> Result<Option<&Map<String, Value>>, String> {
        match self.object.get("Channel") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Object(object)) => Ok(Some(object)),
            Some(_) => Err("gate: box payload Channel is not an object".to_owned()),
        }
    }
}

/// The data channel the `Channel` object `object` asks for, as [`Payload::channel`] reads it; else the usage line.
fn channel_of(object: &Map<String, Value>) -> Result<Channel, String> {
    let address = channel_address(object, "Address")?;
    if address.is_unspecified() {
        return Err("gate: box payload Channel Address must not be the unspecified address 0.0.0.0".to_owned());
    }
    if address.is_loopback() && !cfg!(feature = "test-seams") {
        return Err(format!("gate: box payload Channel Address must not be a loopback address: {address}"));
    }
    Ok(Channel {
        address,
        peer: channel_address(object, "Peer")?,
        box_proof: channel_proof(object, "BoxProof")?,
        pc_proof: channel_proof(object, "PcProof")?,
    })
}

/// The `Channel` field `Length`, a whole number of bytes; else the usage line saying the channel lacks it or that it is
/// not one, which shows no value.
fn channel_length(object: &Map<String, Value>) -> Result<u64, String> {
    match object.get("Length") {
        None | Some(Value::Null) => Err("gate: box payload Channel lacks Length".to_owned()),
        Some(length) => length
            .as_u64()
            .ok_or_else(|| "gate: box payload Channel Length is not a whole number of bytes".to_owned()),
    }
}

/// The `Channel` field `Sha256`, [`SHA256_DIGITS`] lower-case hex digits; else the usage line, which shows no value.
fn channel_sha256(object: &Map<String, Value>) -> Result<[u8; SHA256_BYTES], String> {
    let text = channel_text(object, "Sha256")?;
    hex_array(text).ok_or_else(|| format!("gate: box payload Channel Sha256 is not {SHA256_DIGITS} lower-case hex digits"))
}

/// The `N` bytes `text` spells in `2 * N` lower-case hex digits; `None` for any other text.
fn hex_array<const N: usize>(text: &str) -> Option<[u8; N]> {
    if !is_lower_hex(text, 2 * N) {
        return None;
    }
    let mut bytes = [0_u8; N];
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (byte, pair) in bytes.iter_mut().zip(pairs) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(bytes)
}

/// The text of the `Channel` field `key`; else the usage line saying the channel lacks it (absent, null or empty) or
/// that it is not a text.
fn channel_text<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    match object.get(key) {
        None | Some(Value::Null) => Err(format!("gate: box payload Channel lacks {key}")),
        Some(Value::String(text)) if text.is_empty() => Err(format!("gate: box payload Channel lacks {key}")),
        Some(Value::String(text)) => Ok(text),
        Some(_) => Err(format!("gate: box payload Channel {key} is not a text")),
    }
}

/// The IPv4 address of the `Channel` field `key`, in its dotted form; else the usage line, the value shown escaped.
fn channel_address(object: &Map<String, Value>, key: &str) -> Result<std::net::Ipv4Addr, String> {
    let text = channel_text(object, key)?;
    text.parse()
        .map_err(|_| format!("gate: box payload Channel {key} is not an IPv4 address: {}", escaped(text)))
}

/// The proof of the `Channel` field `key`, [`PROOF_DIGITS`] lower-case hex digits; else the usage line, which does not
/// show the value.
fn channel_proof(object: &Map<String, Value>, key: &str) -> Result<Proof, String> {
    let text = channel_text(object, key)?;
    hex_array(text)
        .map(Proof)
        .ok_or_else(|| format!("gate: box payload Channel {key} is not {PROOF_DIGITS} lower-case hex digits"))
}

/// The most characters a drain session id, the payload's `Session`, may have.
pub const MOST_SESSION_CHARS: usize = 64;

/// Whether `text` is a drain session id: 1 to [`MOST_SESSION_CHARS`] ASCII letters, digits, `_` and `-`, so it names
/// one file of the drain's folders and nothing else.
#[must_use]
pub fn is_session_id(text: &str) -> bool {
    (1..=MOST_SESSION_CHARS).contains(&text.len())
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

/// What `gate box drain` is asked to do, as the payload's `Action` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainAction {
    /// Raise the barrier, or raise it again, then say how the drain stands.
    Raise,
    /// Say how the drain stands, changing nothing but the removal of dead records.
    Status,
    /// Lift the barrier, then say how the drain stands.
    Lift,
}

/// Whether `job` is a run's job name of the work folder `key` under `form`: `Local\gate-remote-<key>-<nonce>` under
/// [`PathForm::Windows`], `gate-remote-<key>-<nonce>` under [`PathForm::Unix`], the nonce 12 hex digits, as the client
/// names it.
#[must_use]
pub fn is_job_name(job: &str, key: &str, form: PathForm) -> bool {
    is_nonce(job.strip_prefix(form.job_prefix()).and_then(|rest| rest.strip_prefix(key)))
}

/// Whether `job`, read from an interrupted-command record, is a run's job name of the work folder `key` as
/// [`is_job_name`] says, but for the key's case, which a record written under another case of the key may differ in.
#[must_use]
pub fn is_recorded_job_name(job: &str, key: &str, form: PathForm) -> bool {
    let rest = job.strip_prefix(form.job_prefix());
    is_nonce(rest.and_then(|rest| {
        let (named, after) = rest.split_at_checked(key.len())?;
        named.eq_ignore_ascii_case(key).then_some(after)
    }))
}

/// Whether `after_key`, what follows the key in a job name, is `-` and a nonce of 12 hex digits.
fn is_nonce(after_key: Option<&str>) -> bool {
    let nonce = after_key.and_then(|rest| rest.strip_prefix('-'));
    nonce.is_some_and(|nonce| nonce.len() == NONCE_DIGITS && nonce.chars().all(|digit| digit.is_ascii_hexdigit()))
}

/// The hex digits of a run's nonce, as the client draws it.
const NONCE_DIGITS: usize = 12;
/// The hex digits of a run's outputs nonce, as the client draws it.
pub const OUTPUTS_NONCE_DIGITS: usize = 32;
/// The hex digits of a commit's sha.
const COMMIT_SHA_DIGITS: usize = 40;
/// The hex digits that end a work-folder key, after the repo name and a `-`.
const KEY_HASH_DIGITS: usize = 8;

/// Whether `text` is a work-folder key: one or more ASCII letters, digits, `-` and `_`.
#[must_use]
pub fn is_key(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

/// The name of the outputs archive of the work folder `key` for the outputs nonce `nonce`: `<key>-<nonce>.tar.zst`.
/// [`archive_key`] reads it back.
#[must_use]
pub fn archive_file_name(key: &str, nonce: &str) -> String {
    format!("{key}-{nonce}{SUFFIX}")
}

/// The work-folder key of `name` when it is an outputs archive's name as [`archive_file_name`] makes it, with a
/// work-folder key and an outputs nonce of 32 lower-case hex digits; else `None`.
#[must_use]
pub fn archive_key(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(SUFFIX)?;
    let split = stem.len().checked_sub(OUTPUTS_NONCE_DIGITS + 1)?;
    let key = stem.get(..split)?;
    let nonce = stem.get(split..)?.strip_prefix('-')?;
    (is_key(key) && is_lower_hex(nonce, OUTPUTS_NONCE_DIGITS)).then_some(key)
}

/// The `<root>` of the work folder `path`, `<root>\work\<key>` with `work` in any case, without a trailing separator;
/// `None` when `path` is not one.
#[must_use]
pub fn grandparent(path: &str) -> Option<&str> {
    let parent = &path[..path.rfind(['\\', '/'])?];
    let split = parent.rfind(['\\', '/'])?;
    let (root, middle) = (&parent[..split], &parent[split + 1..]);
    (!root.is_empty() && middle.eq_ignore_ascii_case("work")).then_some(root)
}

/// The builder's work root of the work folder `work`, `<root>\work\<key>`, as a path to open: [`grandparent`]'s
/// `<root>` without a trailing separator, a doubled one included, and under [`PathForm::Windows`] a drive's own root
/// with its separator (`D:\`); `None` when `work` is not laid out so, or its `<root>` is only separators, as a Unix
/// `/work/<key>`'s is.
#[must_use]
pub fn work_root(work: &str, form: PathForm) -> Option<String> {
    let root = grandparent(work)?.trim_end_matches(['\\', '/']);
    if root.is_empty() {
        None
    } else if form == PathForm::Windows && root.ends_with(':') {
        Some(format!(r"{root}\"))
    } else {
        Some(root.to_owned())
    }
}

/// Whether `first` and `second` are the same path as `form` compares them: under [`PathForm::Windows`] as
/// [`same_full_path`] does, under [`PathForm::Unix`] byte for byte, since [`is_unix_path`] admits one spelling of each
/// path.
fn same_path(first: &str, second: &str, form: PathForm) -> bool {
    match form {
        PathForm::Windows => same_full_path(first, second),
        PathForm::Unix => first == second,
    }
}

/// Whether `first` and `second` are the same path once made full, without regard to case. Never when a part of
/// `first` other than `.` or `..` ends in `.` or a space, which making the path full would drop, so the path that
/// passes is the one opened.
fn same_full_path(first: &str, second: &str) -> bool {
    let renamed = first
        .split(['\\', '/'])
        .any(|part| !matches!(part, "." | "..") && part.ends_with(['.', ' ']));
    let full = |path: &str| std::path::absolute(path).map(|full| ordinal_upper(&full.to_string_lossy())).ok();
    !renamed && matches!((full(first), full(second)), (Some(first_full), Some(second_full)) if first_full == second_full)
}

/// The line saying the value at the payload key `key` is not an object of texts.
fn not_an_object(key: &str) -> String {
    format!("gate: box payload {key} is not an object of texts")
}

fn not_a_key(key: &str) -> String {
    format!("gate: box payload Key is not a work-folder key: {}", escaped(key))
}

/// The line refusing a run whose payload named no 40-hex commit as the snapshot `what`, showing `value` as it is.
fn not_a_snapshot(what: &str, value: &str) -> String {
    format!("gate: remote run payload's {what} '{}' is not a 40-hex commit sha", escaped(value))
}

/// `text` with each character mapped to its simple uppercase, as .NET's `OrdinalIgnoreCase` compares: a character
/// whose uppercase is more than one character is kept.
#[must_use]
pub fn ordinal_upper(text: &str) -> String {
    text.chars()
        .map(|character| {
            let mut upper = character.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(single), None) => single,
                _ => character,
            }
        })
        .collect()
}

/// Whether `text` is a version in the one spelling a Godot or Unreal Engine install's folder has: three dot-separated
/// parts, each of one to [`MAX_PART_DIGITS`] ASCII digits with no leading zero unless the part is `0`, as the godot and
/// unreal probes spell the version an install reports.
#[must_use]
pub fn is_canonical_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    let canonical = |part: &&str| {
        (1..=MAX_PART_DIGITS).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit()) && (*part == "0" || !part.starts_with('0'))
    };
    parts.len() == 3 && parts.iter().all(canonical)
}

/// The prefix a Blender install's folder may carry before its version, as Blender's Windows installer names it.
const BLENDER_FOLDER_PREFIX: &str = "Blender ";

/// Whether `name` is a version as a folder or a registry key names one: one to three dot-separated runs of ASCII
/// digits, each of 1 to [`MAX_PART_DIGITS`] digits, such as `4.8` or `4.7.2`.
#[must_use]
pub fn is_version_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    let part = |part: &&str| (1..=MAX_PART_DIGITS).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit());
    (1..=3).contains(&parts.len()) && parts.iter().all(part)
}

/// The version a Blender install's folder is named for: the name with an optional leading `Blender ` removed, when the
/// rest is a version name ([`is_version_name`]), so `Blender 5.2` gives `5.2` and `5.2.2` gives itself. `None` for any
/// other name, such as `Blender`, `5.x` or `Blender 5.2 LTS`.
#[must_use]
pub fn blender_folder_version(name: &str) -> Option<&str> {
    let version = name.strip_prefix(BLENDER_FOLDER_PREFIX).unwrap_or(name);
    is_version_name(version).then_some(version)
}

/// Whether `version` meets the version a folder is named for, `folder`: each part `folder` gives equals `version`'s
/// part at the same place, so `5.2` meets `5.2.2` and `5.2.2` meets only `5.2.2`.
#[must_use]
pub fn version_meets(folder: &str, version: &str) -> bool {
    let mut given = version.split('.');
    folder.split('.').all(|part| given.next() == Some(part))
}

/// Whether `value` is a path absolute on a drive, `X:\…` or `X:/…`, with no character below U+0020.
#[must_use]
pub fn is_drive_path(value: &str) -> bool {
    let rooted = matches!(value.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic());
    rooted && !value.chars().any(|character| character < ' ')
}

/// Whether `value` is an absolute Unix path in its one spelling: `/` and one or more names, with no `\`, no character
/// below U+0020, and no name that is empty (`//`), `.` or `..`. A single trailing `/` is allowed here, as a trailing
/// separator is on a drive; [`Payload::work_folder`] refuses it.
#[must_use]
pub fn is_unix_path(value: &str) -> bool {
    let Some(names) = value.strip_prefix('/') else {
        return false;
    };
    let names = names.strip_suffix('/').unwrap_or(names);
    !names.is_empty()
        && !value.chars().any(|character| character < ' ' || character == '\\')
        && names.split('/').all(|name| !matches!(name, "" | "." | ".."))
}

fn object(word: &str) -> Result<Map<String, Value>, String> {
    let bytes = STANDARD.decode(word).map_err(|error| error.to_string())?;
    let json = String::from_utf8(bytes).map_err(|error| format!("the decoded bytes are not UTF-8: {error}"))?;
    match serde_json::from_str(&json).map_err(|error| error.to_string())? {
        Value::Object(map) => Ok(map),
        _ => Err("the JSON is not an object".to_owned()),
    }
}

/// The identity variables a run's payload may set for its back commit.
pub const IDENTITY_NAMES: [&str; 6] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];

impl Payload {
    /// The payload's `Identity`: only the git author and committer variables ([`IDENTITY_NAMES`]), none holding a
    /// NUL; else the usage line, the name shortened and escaped.
    ///
    /// # Errors
    ///
    /// The usage line of an `Identity` that is no object of texts, names another variable, or holds a NUL.
    pub fn identity(&self) -> Result<Vec<(String, String)>, String> {
        let pairs = self.pairs("Identity")?;
        for (name, value) in &pairs {
            if !IDENTITY_NAMES.contains(&name.as_str()) {
                return Err(format!(
                    "gate: box payload Identity may set only GIT_AUTHOR_* and GIT_COMMITTER_* names: {}",
                    shown_name(name).escape_debug()
                ));
            }
            if value.contains('\0') {
                return Err(format!("gate: box payload Identity {name} holds a NUL"));
            }
        }
        Ok(pairs)
    }

    /// The payload's `Env`: the caller's variables for the command, each pair a name and a value the gate can set; none
    /// when the key is absent or null. Else the usage line: a list over its cap (`gate_args::MOST_ENV_NAMES`,
    /// `gate_args::MOST_ENV_BYTES`), a name the gate sets itself, a `GATE_` name, a machine path, a name or value no
    /// environment block carries ([`env_refusal`]), or a name given twice in any ASCII case.
    ///
    /// The cap is read from the raw object before any pair of it is checked, so a request over the cap is refused
    /// without its pairs being copied.
    ///
    /// # Errors
    ///
    /// The usage line of an `Env` refused so, or that is no object of texts.
    pub fn caller_env(&self) -> Result<Vec<(String, String)>, String> {
        let (names, bytes) = self.pair_size("Env")?.unwrap_or_default();
        if over_cap(names, bytes) {
            return Err(EnvRefusal::OverCap.box_line(""));
        }
        let pairs = self.pairs("Env")?;
        for (name, value) in &pairs {
            if let Some(refusal) = env_refusal(name, value) {
                return Err(refusal.box_line(&escaped(&shown_name(name))));
            }
        }
        if let Some(twice) = repeated_name(pairs.iter().map(|(name, _)| name.as_str())) {
            return Err(EnvRefusal::Twice.box_line(&escaped(&shown_name(twice))));
        }
        Ok(pairs)
    }
}

/// The line the box says when another run holds the work folder `key`, just after its refusal tag.
#[must_use]
pub fn busy_line(key: &str) -> String {
    format!("gate: remote work folder {key} is busy")
}

/// How the line of [`work_folder_waiting_line`] begins, before the work folder's key.
const WORK_FOLDER_WAITING: &str = "gate: remote waiting for work folder ";

/// The line the box says when it starts to wait for the work folder `key` another run still holds.
#[must_use]
pub fn work_folder_waiting_line(key: &str) -> String {
    format!("{WORK_FOLDER_WAITING}{key}: another run still holds it")
}

/// Whether `text`, a line without its stamp, is the box's [`work_folder_waiting_line`] of any work folder.
#[must_use]
pub fn is_work_folder_waiting_line(text: &str) -> bool {
    text.starts_with(WORK_FOLDER_WAITING)
}

/// The line the box says when it takes the work folder `key` after it said [`work_folder_waiting_line`], `seconds`
/// whole seconds later.
#[must_use]
pub fn work_folder_took_line(key: &str, seconds: u64) -> String {
    format!("gate: remote took work folder {key} after {seconds} s")
}

/// Why the box refused a run, as its refusal tag names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Another run holds the work folder.
    Busy,
    /// The work folder's dotnet tools could not be restored.
    Tools,
    /// The work folder could not be cleared or laid out for the run's repos.
    Layout,
    /// The work folder does not hold the inputs the run's `InputsDigest` names.
    Inputs,
    /// The work folder does not hold the PC's build the run's `SentDigest` names.
    Sent,
    /// The run asked for the builder's desktop and could not have it: nobody is logged on at the console or it is
    /// locked, another user holds it, or another run held the desktop for the whole wait the run gave.
    Desktop,
    /// The run had the builder's desktop, but the desktop helper runs another build than the box: a push may have
    /// replaced the box's gate while it waited for the desktop, so a new box may run it.
    Replaced,
    /// The desktop helper the run would hand its command to is not installed where only administrators can change it.
    Install,
    /// The repo's LFS store does not hold what the run's snapshot's pointers name as its `LfsDigest` says.
    Lfs,
    /// A drain barrier stands on the builder, an older run waits in the drain's line, or the run's drain session has
    /// ended.
    Drain,
    /// Every one of the builder's own slots is held.
    Full,
    /// Another session's critical claim holds the whole builder.
    Critical,
    /// This critical run waits for work that is still going on the builder.
    Going,
    /// The run is critical and the builder has no slot count that reads.
    Uncounted,
    /// The data channel did not complete: nothing was installed. A pull's outputs archive is kept; a put's stage is
    /// removed.
    Channel,
    /// The run holds a `--lock` (`RunLock`) the builder cannot give it.
    Lock,
    /// A write to the work volume begun by an earlier check has not returned.
    Wedged,
}

impl Refusal {
    /// The word the refusal tag names it by.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Refusal::Busy => "busy",
            Refusal::Tools => "tools",
            Refusal::Layout => "layout",
            Refusal::Inputs => "inputs",
            Refusal::Sent => "sent",
            Refusal::Desktop => "desktop",
            Refusal::Replaced => "replaced",
            Refusal::Install => "install",
            Refusal::Lfs => "lfs",
            Refusal::Drain => "drain",
            Refusal::Full => "full",
            Refusal::Critical => "critical",
            Refusal::Going => "going",
            Refusal::Uncounted => "uncounted",
            Refusal::Channel => "channel",
            Refusal::Lock => "lock",
            Refusal::Wedged => "wedged",
        }
    }
}

/// The line the box says when it could not clear or lay out the work folder of the repo `repo` for `why`, just after
/// its refusal tag; the PC passes it on as it runs the command itself.
#[must_use]
pub fn layout_line(repo: &str, why: &str) -> String {
    format!("gate: not routed: the builder could not clear {repo}'s work folder: {why}")
}

/// The line the box says when the work folder `key` could not restore its dotnet tools, just after its refusal tag.
#[must_use]
pub fn tools_line(key: &str) -> String {
    format!("gate: remote work folder {key} could not restore its dotnet tools")
}

/// The line the box says when the work folder `key` could not run the restore a routed dotnet command's framework
/// override needs before it (its `PreRestore`), just after its refusal tag.
#[must_use]
pub fn pre_restore_line(key: &str) -> String {
    format!("gate: remote work folder {key} could not restore its framework override")
}

/// The start marker the box says on stderr just before it starts the command of the run whose payload carries `nonce`:
/// `gate-remote-started: <nonce>`. A call that said it is past the banner, so the client never makes it again.
///
/// The nonce only tells runs apart: it is no secret, as it is on the box's and ssh's command lines. That a command
/// cannot forge a refusal rests on the box saying this line before the command can run any code (before it creates
/// the command's process, or, in a desktop run, before it resumes the process the helper created suspended), and on
/// the client ignoring every refusal tag once it has seen this line, whatever order the two came in.
#[must_use]
pub fn started_line(nonce: &str) -> String {
    format!("gate-remote-started: {nonce}")
}

/// The build-server settings a gate gives its command for the run `run`, each name with its value: the compiler
/// server's pipe, `MSBuild`'s node handshake and the PDB server's endpoint named by the run, so no other run's command
/// uses the servers this one starts, and the `MSBuild` server, the compiler server and node reuse off. Both boxes and
/// the PC's gate set these.
#[must_use]
pub fn build_server_settings(run: &str) -> [(&'static str, String); 7] {
    [
        ("SharedCompilationId", run.to_owned()),
        ("MSBUILDNODEHANDSHAKESALT", run.to_owned()),
        ("_MSPDBSRV_ENDPOINT_", run.to_owned()),
        ("MSBUILDUSESERVER", "0".to_owned()),
        ("DOTNET_CLI_USE_MSBUILD_SERVER", "0".to_owned()),
        ("UseSharedCompilation", "false".to_owned()),
        ("MSBUILDDISABLENODEREUSE", "1".to_owned()),
    ]
}

/// The variable a gate sets for each command it runs under a load-adjusted ceiling: the absolute path of the file
/// holding the command's ceiling reading ([`ceiling_reading_text`]). A gate with no reading to give removes an inherited
/// one, so a nested command never reads its parent's file. Both boxes and the PC's gate set it.
pub const CEILING_FILE_VARIABLE: &str = "GATE_CEILING_FILE";

/// The text of a ceiling reading: `{"v":1,"ceiling_s":<n>,"adjusted_s":<s>}`, the ceiling in whole seconds the kill
/// compares the command's load-adjusted seconds against, and those seconds as of the last sample with one decimal
/// place, `null` once the sampler has failed. No spaces and no line end. Both boxes and the PC's gate write it.
#[must_use]
pub fn ceiling_reading_text(ceiling_s: u64, adjusted_s: Option<f64>) -> String {
    let adjusted = adjusted_s.map_or_else(|| "null".to_owned(), |seconds| format!("{seconds:.1}"));
    format!(r#"{{"v":1,"ceiling_s":{ceiling_s},"adjusted_s":{adjusted}}}"#)
}

/// The refusal tag the box says on stderr just before the human line of a refusal of the run whose payload carries
/// `nonce`: `gate-remote-refused: <nonce> <word>` ([`Refusal::word`]). The client reads a refusal from this line alone.
///
/// The nonce is no secret, as [`started_line`] says: a command can say this line too, and the client ignores it
/// because the box's start marker came before anything the command says.
#[must_use]
pub fn refused_line(nonce: &str, refusal: Refusal) -> String {
    format!("gate-remote-refused: {nonce} {}", refusal.word())
}

/// Why the box killed the command of a run itself: its load-adjusted ceiling, or the backstop of five ceilings of wall
/// time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxKill {
    /// The command's load-adjusted clock reached its ceiling.
    TimedOut,
    /// The command ran five ceilings of wall time, its clock not having reached the ceiling, or its sampler failed.
    Backstop,
}

impl BoxKill {
    /// The kill a box's `is_backstop` says: the backstop, else its ceiling.
    #[must_use]
    pub fn of(is_backstop: bool) -> BoxKill {
        if is_backstop { BoxKill::Backstop } else { BoxKill::TimedOut }
    }

    /// The word the kill tag names it by, the verdict it gives the run.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            BoxKill::TimedOut => "timed-out",
            BoxKill::Backstop => "backstop",
        }
    }
}

/// The kill tag the box says on stderr just after its kill line, when it killed the command of the run whose payload
/// carries `nonce` itself: `gate-remote-killed: <nonce> timed-out|backstop`. The client reads the box's kill from this
/// line alone, as a status 124 is also what a stopped job or the command itself may end with.
#[must_use]
pub fn killed_line(nonce: &str, kill: BoxKill) -> String {
    format!("gate-remote-killed: {nonce} {}", kill.word())
}

/// The line the box says on stderr once its watch of the command of the run whose payload carries `nonce` ended and its
/// readers drained: the load-adjusted seconds it counted, to three decimals, as the journal keeps them,
/// `gate-remote-adjusted: <nonce> <s.sss>`. Never said once its sampler failed.
#[must_use]
pub fn adjusted_line(nonce: &str, seconds: f64) -> String {
    format!("{}{seconds:.3}", adjusted_prefix(nonce))
}

/// The prefix of the adjusted line ([`adjusted_line`]) of the run whose payload carries `nonce`, its seconds after it.
#[must_use]
pub fn adjusted_prefix(nonce: &str) -> String {
    format!("gate-remote-adjusted: {nonce} ")
}

/// The line the Windows box says on stderr once its watch of a command of the run whose payload carries `nonce` ended:
/// the most memory the command's job had committed at once, in whole bytes, `gate-remote-peak-commit: <nonce> <bytes>`.
/// Said right before the status line ([`status_line`]) of a command that exited, and before the kill tag
/// ([`killed_line`]) of one the box killed; never said when the job cannot be read.
#[must_use]
pub fn peak_commit_line(nonce: &str, bytes: u64) -> String {
    format!("{}{bytes}", peak_commit_prefix(nonce))
}

/// The prefix of the peak commit line ([`peak_commit_line`]) of the run whose payload carries `nonce`, its bytes after
/// it.
#[must_use]
pub fn peak_commit_prefix(nonce: &str) -> String {
    format!("gate-remote-peak-commit: {nonce} ")
}

/// The CPU a run's command used and how many processes it ran, the command's own process included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuUsed {
    /// The user time, in whole microseconds.
    pub user: u64,
    /// The system time, in whole microseconds.
    pub system: u64,
    /// How many processes the command ran.
    pub processes: u32,
    /// Whether `processes` is a floor, as from a box that samples its command's processes; an exact count otherwise.
    pub at_least: bool,
}

impl CpuUsed {
    /// The figure of `user` and `system` time in 100 ns ticks, as the systems' reads are counted, each cut to whole
    /// microseconds, and of `processes` processes, a floor when `at_least`.
    #[must_use]
    pub fn of_ticks(user: u64, system: u64, processes: u32, at_least: bool) -> CpuUsed {
        CpuUsed {
            user: user / 10,
            system: system / 10,
            processes,
            at_least,
        }
    }

    /// [`CpuUsed::user`] as a duration.
    #[must_use]
    pub fn user_time(&self) -> SignedDuration {
        duration_of_micros(self.user)
    }

    /// [`CpuUsed::system`] as a duration.
    #[must_use]
    pub fn system_time(&self) -> SignedDuration {
        duration_of_micros(self.system)
    }
}

/// `micros` microseconds as a duration, which holds any such count.
fn duration_of_micros(micros: u64) -> SignedDuration {
    SignedDuration::from_nanos_i128(i128::from(micros) * 1_000)
}

/// The line a box says on stderr once the command of the run whose payload carries `nonce` ended: the CPU it used, user
/// then system, in whole microseconds, how many processes it ran, and whether that count is exact or a floor,
/// `gate-remote-cpu: <nonce> <user> <system> <processes> exact|least`. The Windows box says it
/// of a command it killed too, before the kill tag ([`killed_line`]); the Unix box only of one that exited by itself, as a
/// signal may end the command's own process before it reaped its children. Never said when the figure cannot be read,
/// for a client gone, or for a warm-up, a stage preparation or a cross build.
#[must_use]
pub fn cpu_line(nonce: &str, used: &CpuUsed) -> String {
    let count = if used.at_least { AT_LEAST } else { EXACT };
    format!("{}{} {} {} {count}", cpu_prefix(nonce), used.user, used.system, used.processes)
}

/// The prefix of the CPU line ([`cpu_line`]) of the run whose payload carries `nonce`, its figure after it.
#[must_use]
pub fn cpu_prefix(nonce: &str) -> String {
    format!("gate-remote-cpu: {nonce} ")
}

/// The figure `text` spells when it is exactly what the CPU line ([`cpu_line`]) carries after its prefix: three counts
/// of ASCII digits, fitting their fields, and one of the two words, a single space between each; `None` for anything
/// else.
#[must_use]
pub fn cpu_used(text: &str) -> Option<CpuUsed> {
    let mut words = text.split(' ');
    let used = CpuUsed {
        user: whole_count(words.next()?)?,
        system: whole_count(words.next()?)?,
        processes: u32::try_from(whole_count(words.next()?)?).ok()?,
        at_least: match words.next()? {
            EXACT => false,
            AT_LEAST => true,
            _ => return None,
        },
    };
    words.next().is_none().then_some(used)
}

/// The count `text` spells in ASCII digits alone; `None` for anything else, a count too large included.
fn whole_count(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// The word of a CPU line whose process count is exact.
const EXACT: &str = "exact";
/// The word of a CPU line whose process count is a floor.
const AT_LEAST: &str = "least";

/// The line the Windows box says on stderr once a command of the run whose payload carries `nonce` exited by itself and
/// its readers drained: the command's whole exit code `code`, as an unsigned 32-bit decimal, `gate-remote-status:
/// <nonce> <code>`. ssh passes on only the low byte of the box's own exit, so the client reads the whole code from this
/// line. Never said for a kill, a client gone, a failed wait, a command that never started, or a stage preparation.
#[must_use]
pub fn status_line(nonce: &str, code: u32) -> String {
    format!("{}{code}", status_prefix(nonce))
}

/// The prefix of the status line ([`status_line`]) of the run whose payload carries `nonce`, its code after it.
#[must_use]
pub fn status_prefix(nonce: &str) -> String {
    format!("gate-remote-status: {nonce} ")
}

/// The line the box says on stderr just before it checks out the snapshot of the run whose payload carries `nonce`:
/// `gate-remote-checkout: <nonce> start`. The client reads it only before the start marker ([`started_line`]), so no
/// command can forge it.
#[must_use]
pub fn checkout_start_line(nonce: &str) -> String {
    format!("{}start", checkout_prefix(nonce))
}

/// The line the box says on stderr once its checkout of the run whose payload carries `nonce` succeeded, with the
/// seconds it took to three decimals, as [`adjusted_line`] writes them: `gate-remote-checkout: <nonce> done <s.sss>`.
/// A checkout that fails says none.
#[must_use]
pub fn checkout_done_line(nonce: &str, seconds: f64) -> String {
    format!("{}done {seconds:.3}", checkout_prefix(nonce))
}

/// The prefix of the checkout lines ([`checkout_start_line`], [`checkout_done_line`]) of the run whose payload carries
/// `nonce`, their word after it.
#[must_use]
pub fn checkout_prefix(nonce: &str) -> String {
    format!("gate-remote-checkout: {nonce} ")
}

/// What a box says on standard error, before why, when its preflight refuses the builder's work root: the Windows box
/// when an account other than SYSTEM, Administrators, `TrustedInstaller` and the box's user may write in the root, or in
/// a folder above it, or anyone else may empty, remove, re-permission or take one; the Unix box when the root is not the
/// box user's own or others may write in it. The box says its version line first and exits [`ROOT_STATUS`]; the client
/// and `gate check --builder` read the refusal by this prefix.
pub const ROOT_UNSAFE: &str = "gate: the builder's work root is not locked down: ";

/// The exit status of a box whose preflight refused its work root with [`ROOT_UNSAFE`].
pub const ROOT_STATUS: u8 = 1;

/// What the box says on standard error, before why, when its preflight cannot hold the builder's work root because
/// another process has it open with delete access, or without sharing reading, and the root and the folders above pass
/// all the same: the root is not unsafe, only busy, so the line carries no installer step. The Windows box says it, its
/// version line said first, and exits [`ROOT_STATUS`].
pub const ROOT_BUSY: &str = "gate: the builder's work root is busy: ";

/// The box's line refusing its work root for `why`, shown escaped, and naming the installer step `installer_step` that
/// locks it down ([`ROOT_UNSAFE`]); each box names its own step, as the two installers differ.
#[must_use]
pub fn root_unsafe_line(why: &str, installer_step: &str) -> String {
    format!(
        "{ROOT_UNSAFE}{}; run the installer's \"Gate work root\" step ({installer_step})",
        escaped(why)
    )
}

/// The box's line saying its work root is busy for `why`, shown escaped ([`ROOT_BUSY`]).
#[must_use]
pub fn root_busy_line(why: &str) -> String {
    format!("{ROOT_BUSY}{}", escaped(why))
}

/// What a probe found of one tool, as the preflight says it ([`tool_line`]) and the client reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probed {
    /// It ran, and its version reads as this text: a tool the box has several installs of names every version found,
    /// `,`-joined.
    Version(String),
    /// It ran, and no version reads in what it wrote, or it exited non-zero.
    Present,
    /// It is not found.
    Missing,
    /// It was not probed to an answer, for this reason.
    Skipped(String),
}

/// What a probe whose program ran to its exit found: present when it exited non-zero (`succeeded` false) or its first
/// line holds no version ([`version_of`]); else that version.
#[must_use]
pub fn probed(succeeded: bool, stdout: &[u8], stderr: &[u8]) -> Probed {
    if !succeeded {
        return Probed::Present;
    }
    version_of(&String::from_utf8_lossy(stdout), &String::from_utf8_lossy(stderr)).map_or(Probed::Present, Probed::Version)
}

/// The line the preflight says for the tool `name`, as its probe found it: `gate: remote tool <name> <version>`,
/// `present`, `missing` or `skipped: <why>`, the name and the reason escaped, as either may come from outside.
#[must_use]
pub fn tool_line(name: &str, probed: &Probed) -> String {
    let name = escaped(name);
    match probed {
        Probed::Version(version) => format!("gate: remote tool {name} {version}"),
        Probed::Present => format!("gate: remote tool {name} present"),
        Probed::Missing => format!("gate: remote tool {name} missing"),
        Probed::Skipped(why) => format!("gate: remote tool {name} skipped: {}", escaped(why)),
    }
}

/// The start of the line the preflight says for each user tool its payload's `UserTools` names ([`user_tool_line`]).
pub const USER_TOOL_PREFIX: &str = "gate: remote user tool ";

/// The line the preflight says for the user tool at the home-relative `path`, as the record of the builder's copy
/// gives its fingerprint: `gate: remote user tool <path> <fingerprint>`, or `missing` when there is none it can read,
/// the path escaped, as it comes from outside.
#[must_use]
pub fn user_tool_line(path: &str, recorded: Option<&str>) -> String {
    format!("{USER_TOOL_PREFIX}{} {}", escaped(path), recorded.unwrap_or("missing"))
}

/// The program and arguments a probe of the tool `name` runs to read its version; `None` for every other name, which each
/// box probes its own way (Godot, Unreal, the .NET Framework SDKs) or answers as unknown. cargo-nextest is run as the
/// plugin itself, never through cargo, which would read a `.cargo\config.toml` in every folder above its working folder
/// and run the alias one defines.
#[must_use]
pub fn runs_probe(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    match name {
        "rust" => Some(("rustc", &["--version"])),
        "cargo-nextest" => Some(("cargo-nextest", &["nextest", "--version"])),
        "node" => Some(("node", &["--version"])),
        "pnpm" => Some(("pnpm", &["--version"])),
        "pwsh" => Some(("pwsh", &["--version"])),
        "ffmpeg" => Some(("ffmpeg", &["-version"])),
        "git-lfs" => Some(("git-lfs", &["version"])),
        "uv" => Some(("uv", &["--version"])),
        _ => None,
    }
}

/// The version each non-empty line of a `dotnet --list-sdks` listing starts with, in listing order: the line's first
/// word, before the `[<folder>]` dotnet writes after it.
#[must_use]
pub fn sdk_versions(listing: &str) -> Vec<&str> {
    listing.lines().filter_map(|line| line.split_whitespace().next()).collect()
}

/// The SDK list of a `dotnet --list-sdks` listing: the first word of each non-empty line, joined by `,` ([`sdk_versions`]);
/// `none` when there is none.
#[must_use]
pub fn sdk_list(listing: &str) -> String {
    let versions = sdk_versions(listing);
    if versions.is_empty() { "none".to_owned() } else { versions.join(",") }
}

/// The line `gate box volume` says when its write to the work volume returned in time; after a write that failed, the
/// error follows it as ` (<error>)`.
pub const VOLUME_ANSWERS: &str = "gate: remote volume answers";

/// The line `gate box volume` says while a write to the work volume has not returned.
pub const VOLUME_STUCK: &str = "gate: remote volume stuck: a write has not returned for 20 s";

/// The line a preflight says when a write to the work volume begun by an earlier check has not returned.
pub const WEDGED_LINE: &str = "gate: remote work volume is stuck: a write begun by an earlier check has not returned";

/// What the preflight's version line starts with; the client reads the build version the box says after it.
pub const VERSION_PREFIX: &str = "gate: remote version ";

/// The preflight's version line, `gate: remote version <v>`, the version as `gate --version` says it after `gate `
/// ([`build_version`]).
#[must_use]
pub fn version_line() -> String {
    format!("{VERSION_PREFIX}{}", build_version())
}

/// What the warm line starts with: the trailing space keeps the client from reading a `gate: remote warm-up` line as one.
pub const WARM_PREFIX: &str = "gate: remote warm ";

/// The warm line, `gate: remote warm <hash>`, or `gate: remote warm none` without a warm record's hash.
#[must_use]
pub fn warm_line(hash: Option<&str>) -> String {
    format!("{WARM_PREFIX}{}", hash.unwrap_or("none"))
}

/// What the line saying a bare repository was created starts with.
pub const CREATED_PREFIX: &str = "gate: remote created ";

/// The line saying the preflight creates the bare repository `bare`, `gate: remote created <bare>`, the path escaped.
#[must_use]
pub fn created_line(bare: &str) -> String {
    format!("{CREATED_PREFIX}{}", escaped(bare))
}

/// What the preflight's SDK list line starts with.
pub const SDKS_PREFIX: &str = "gate: remote sdks ";

/// The preflight's SDK list line, `gate: remote sdks <list>`, the list ([`sdk_list`]) escaped, as `dotnet` wrote it.
#[must_use]
pub fn sdks_line(list: &str) -> String {
    format!("{SDKS_PREFIX}{}", escaped(list))
}

/// The line saying why the preflight could not read the SDK list: `gate: remote could not read the SDK list: <message>`.
#[must_use]
pub fn sdks_failure(message: &str) -> String {
    format!("gate: remote could not read the SDK list: {message}")
}

/// The line saying the work folder's tree is new, which the client raises a run's ceiling for.
pub const NEW_WORK_TREE: &str = "gate: remote new work tree";

/// What the box's `lfs` diff says first, the count of the objects its store lacks after it.
pub const LFS_NEED: &str = "gate-remote-lfs: need ";
/// What each line of the box's `lfs` diff naming an object its store lacks starts with, the oid after it.
pub const LFS_OID: &str = "gate-remote-lfs: oid ";
/// What the box's `lfs` put says once it installed the objects, the count installed or kept after it.
pub const LFS_INSTALLED: &str = "gate-remote-lfs: installed ";
/// The start of the box's line for a run it refused `lfs` because it could not make the run's LFS scratch folder, the
/// reason after it; the PC reads it to say why the run falls back.
pub const LFS_NO_SCRATCH: &str = "gate: remote cannot make the run's LFS scratch folder: ";
/// The start of the box's line for a run whose LFS content is not what the snapshot needs, the work folder's key after
/// it, then [`LFS_NOT_THE_SNAPSHOTS`] and the box's reason.
pub const LFS_NOT_THE_SNAPSHOTS_START: &str = "gate: remote lfs of work folder ";
/// What comes between the key and the box's reason in the line [`LFS_NOT_THE_SNAPSHOTS_START`] starts.
pub const LFS_NOT_THE_SNAPSHOTS: &str = " is not the snapshot's: ";

/// What a pair run's back commits line starts with.
pub const BACK_COMMITS_PREFIX: &str = "gate: remote back commits: ";

/// What a pair run says when its back commits were not all pushed, or were never made because the run ended before
/// them: the PC applies nothing.
pub const BACK_COMMITS_FAILED: &str = "gate: remote back commits: failed";

/// The line a box says on stderr once a single repository's run command ended and its back commit was not made
/// because the command left the tree as the snapshot had it: there is nothing for the PC to bring back,
/// `gate-remote-back-none: <nonce>`. It is unstamped, and the client matches the whole line as it came, so no output
/// of a command, a git filter or a restore, which the box stamps, and no login script, which does not know the nonce,
/// reads as one.
#[must_use]
pub fn back_none_line(nonce: &str) -> String {
    format!("gate-remote-back-none: {nonce}")
}

/// The line a pair run says once every back commit is pushed: [`BACK_COMMITS_PREFIX`] and, for each repo of `commits`,
/// the main one first, its name and its back commit, or `none` for a repo whose tree is unchanged, comma-separated.
#[must_use]
pub fn back_commits_line(commits: &[(&str, Option<&str>)]) -> String {
    let named: Vec<String> = commits
        .iter()
        .map(|(name, commit)| format!("{name} {}", commit.unwrap_or("none")))
        .collect();
    format!("{BACK_COMMITS_PREFIX}{}", named.join(", "))
}

/// The line a box says on stderr when the command committed on the builder, on top of the run's snapshot: the back
/// commit stands on the snapshot, so the changes reach the PC as uncommitted files. `name` is the repo's on a pair run,
/// `None` on a run of one repo.
#[must_use]
pub fn back_uncommitted_line(name: Option<&str>) -> String {
    format!(
        "gate: remote the command committed on the builder{}: its file changes come back uncommitted, its commits do not",
        in_repo(name)
    )
}

/// The line a box says on stderr when the command left `HEAD` on a commit not made on the run's snapshot, or on none:
/// its changes do not reach the PC. `name` as in [`back_uncommitted_line`].
#[must_use]
pub fn back_left_line(name: Option<&str>) -> String {
    format!(
        "gate: remote the command left the builder on another commit{}: its changes do not come back",
        in_repo(name)
    )
}

/// What a box says of a repo's `HEAD` once its back commit is made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackNote {
    /// The command committed on top of the snapshot ([`back_uncommitted_line`]).
    Uncommitted,
    /// The command left `HEAD` on a commit not made on the snapshot, or on none ([`back_left_line`]).
    Left,
}

/// A back commit's parent, `None` for a commit with none, and the note of its repo.
pub type BackParent = (Option<String>, Option<BackNote>);

/// A repo's name, `None` on a run of one repo, and its note.
pub type NotedRepo<'a> = (Option<&'a str>, Option<BackNote>);

/// The lines a box says once every back commit of a run is pushed, one for each repo of `notes` with a note to say,
/// by its name (`None` on a run of one repo). With any repo [`BackNote::Left`] the PC applies nothing of the run, so
/// only those repos' lines are said.
#[must_use]
pub fn back_note_lines(notes: &[NotedRepo<'_>]) -> Vec<String> {
    let any_left = notes.iter().any(|(_, note)| *note == Some(BackNote::Left));
    notes
        .iter()
        .filter_map(|&(name, note)| match note? {
            BackNote::Left => Some(back_left_line(name)),
            BackNote::Uncommitted => (!any_left).then(|| back_uncommitted_line(name)),
        })
        .collect()
}

/// ` in <name>` for the repo `name` of a pair run, its control characters escaped; nothing for `None`.
fn in_repo(name: Option<&str>) -> String {
    name.map_or_else(String::new, |name| format!(" in {}", escaped(name)))
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::json;

    use super::{
        BACK_COMMITS_FAILED, CROSS_BUILD_START, CROSS_NOT_BROUGHT_BACK, CROSS_STEP_START, CrossBuild, EngineKind, NEW_WORK_TREE, PathForm, Payload,
        Probed, back_commits_line, back_none_line, blender_folder_version, created_line, escaped, first_version, is_cross_not_brought_back,
        is_cross_step_start, probed, root_busy_line, root_unsafe_line, runs_probe, sdk_list, sdks_line, tool_line, version_line, version_meets,
        version_of, version_text, warm_line, work_root,
    };

    #[test]
    fn ceiling_reading_text_gives_the_ceiling_and_the_adjusted_seconds() {
        assert_eq!(
            super::ceiling_reading_text(1800, Some(12.5)),
            r#"{"v":1,"ceiling_s":1800,"adjusted_s":12.5}"#
        );
        assert_eq!(super::ceiling_reading_text(600, Some(0.0)), r#"{"v":1,"ceiling_s":600,"adjusted_s":0.0}"#);
        assert_eq!(
            super::ceiling_reading_text(1, Some(3.04)),
            r#"{"v":1,"ceiling_s":1,"adjusted_s":3.0}"#,
            "one decimal place"
        );
    }

    #[test]
    fn ceiling_reading_text_writes_null_for_unknown_adjusted_seconds() {
        assert_eq!(super::ceiling_reading_text(1800, None), r#"{"v":1,"ceiling_s":1800,"adjusted_s":null}"#);
    }

    #[test]
    fn lower_hex_writes_two_lower_case_digits_a_byte_in_order() {
        assert_eq!(super::lower_hex(&[]), "");
        assert_eq!(super::lower_hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        let every: Vec<u8> = (0..=255).collect();
        let hex = super::lower_hex(&every);
        assert_eq!(hex.len(), 512);
        assert!(super::is_lower_hex(&hex, 512));
        assert_eq!(&hex[2 * 0xab..2 * 0xab + 2], "ab");
    }

    #[expect(clippy::expect_used, reason = "a payload a case cannot build must fail the case loudly")]
    mod cut_wait {
        use std::time::Duration;

        use base64::Engine;
        use base64::engine::general_purpose::STANDARD;
        use serde_json::{Value, json};

        use crate::{CUT_WAIT_CAP_MS, CUT_WAIT_KEY, PathForm, Payload};

        /// What the `CutWaitMs` reader makes of a payload whose `CutWaitMs` is `value`.
        fn read(value: &Value) -> Result<Option<Duration>, String> {
            let payload =
                Payload::decode(&STANDARD.encode(json!({ CUT_WAIT_KEY: value }).to_string()), PathForm::Windows).expect("the payload decodes");
            payload.cut_wait()
        }

        #[test]
        fn cut_wait_is_none_when_absent_or_null() {
            let payload = Payload::decode(&STANDARD.encode("{}"), PathForm::Windows).expect("the payload decodes");
            assert_eq!(payload.cut_wait(), Ok(None), "an absent key asks for no wait");
            assert_eq!(read(&Value::Null), Ok(None), "a null key asks for no wait");
        }

        #[test]
        fn cut_wait_is_capped_at_two_minutes() {
            assert_eq!(read(&json!(1)), Ok(Some(Duration::from_millis(1))));
            assert_eq!(read(&json!(200)), Ok(Some(Duration::from_millis(200))));
            assert_eq!(read(&json!(CUT_WAIT_CAP_MS)), Ok(Some(Duration::from_secs(120))));
            assert_eq!(read(&json!(CUT_WAIT_CAP_MS + 1)), Ok(Some(Duration::from_secs(120))));
            assert_eq!(read(&json!(u64::MAX)), Ok(Some(Duration::from_secs(120))));
        }

        #[test]
        fn cut_wait_refuses_a_value_that_is_not_a_whole_number() {
            let refused = Err("gate: box payload CutWaitMs is not a whole number of milliseconds".to_owned());
            for value in [json!(0), json!(-1), json!(1.5), json!("200"), json!(true), json!([200]), json!({})] {
                assert_eq!(read(&value), refused, "{value}");
            }
        }
    }

    #[expect(clippy::expect_used, reason = "a payload a case cannot build must fail the case loudly")]
    mod channel {
        use std::net::Ipv4Addr;

        use base64::Engine;
        use base64::engine::general_purpose::STANDARD;
        use serde_json::{Value, json};

        use crate::{Channel, PathForm, Payload, PutChannel};

        const BOX_PROOF: &str = "00112233445566778899aabbccddeeff";
        const PC_PROOF: &str = "ffeeddccbbaa99887766554433221100";

        /// The `Channel` object with every field well formed, its builder address `address`.
        fn channel_at(address: &str) -> Value {
            json!({ "Address": address, "Peer": "100.64.0.2", "BoxProof": BOX_PROOF, "PcProof": PC_PROOF })
        }

        /// What the `Channel` reader makes of a payload whose `Channel` is `channel`.
        fn read(channel: &Value) -> Result<Option<Channel>, String> {
            let payload =
                Payload::decode(&STANDARD.encode(json!({ "Channel": channel }).to_string()), PathForm::Windows).expect("the payload decodes");
            payload.channel()
        }

        /// The usage line the `Channel` reader gives for `channel`.
        fn refusal(channel: &Value) -> String {
            read(channel).expect_err("the channel is refused")
        }

        #[test]
        fn a_payload_without_a_channel_asks_for_none() {
            let payload = Payload::decode(&STANDARD.encode("{}"), PathForm::Windows).expect("the payload decodes");
            assert!(payload.channel().expect("no channel is no error").is_none());
            assert!(read(&Value::Null).expect("a null channel is no error").is_none());
        }

        #[test]
        fn a_well_formed_channel_is_read_whole() {
            let channel = read(&channel_at("100.64.0.1"))
                .expect("the channel is read")
                .expect("a channel is asked for");

            assert_eq!(channel.address, Ipv4Addr::new(100, 64, 0, 1));
            assert_eq!(channel.peer, Ipv4Addr::new(100, 64, 0, 2));
            assert_eq!(
                channel.box_proof.bytes(),
                &[
                    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff
                ]
            );
            assert!(channel.pc_proof.matches(&[
                0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00
            ]));
            assert!(!channel.pc_proof.matches(channel.box_proof.bytes()), "another proof does not match");
            assert!(!channel.pc_proof.matches(&[0xff; 15]), "a short proof does not match");
        }

        #[test]
        fn each_malformed_field_is_a_usage_error_naming_it() {
            let with = |key: &str, value: Value| {
                let mut channel = channel_at("100.64.0.1");
                channel[key] = value;
                channel
            };
            let without = |key: &str| {
                let mut channel = channel_at("100.64.0.1");
                channel.as_object_mut().expect("the channel is an object").remove(key);
                channel
            };
            assert_eq!(refusal(&json!("100.64.0.1")), "gate: box payload Channel is not an object");
            for key in ["Address", "Peer", "BoxProof", "PcProof"] {
                assert_eq!(refusal(&without(key)), format!("gate: box payload Channel lacks {key}"), "{key}");
                assert_eq!(refusal(&with(key, json!(""))), format!("gate: box payload Channel lacks {key}"), "{key}");
                assert_eq!(
                    refusal(&with(key, json!(7))),
                    format!("gate: box payload Channel {key} is not a text"),
                    "{key}"
                );
            }
            for bad in ["100.64.0", "100.64.0.256", "100.064.0.1", "::1", "::", "host", " 100.64.0.1"] {
                for key in ["Address", "Peer"] {
                    let line = refusal(&with(key, json!(bad)));
                    assert!(
                        line.starts_with(&format!("gate: box payload Channel {key} is not an IPv4 address: ")),
                        "{key} {bad:?}: {line}"
                    );
                }
            }
            assert_eq!(
                refusal(&channel_at("0.0.0.0")),
                "gate: box payload Channel Address must not be the unspecified address 0.0.0.0"
            );
            for bad in [
                "0011223344556677889900aabbccddeeff",
                "00112233445566778899aabbccddeef",
                "00112233445566778899AABBCCDDEEFF",
                "00112233445566778899aabbccddeefg",
            ] {
                for key in ["BoxProof", "PcProof"] {
                    let line = refusal(&with(key, json!(bad)));
                    assert_eq!(
                        line,
                        format!("gate: box payload Channel {key} is not 32 lower-case hex digits"),
                        "{key} {bad:?}"
                    );
                    assert!(!line.contains(bad), "the line shows no proof: {line}");
                }
            }
        }

        /// A loopback builder address is a test's alone: a build with the test seams takes it, a build without them
        /// refuses it.
        #[test]
        fn a_loopback_address_is_taken_only_with_the_test_seams() {
            for loopback in ["127.0.0.1", "127.0.0.2"] {
                let read = read(&channel_at(loopback));
                if cfg!(feature = "test-seams") {
                    let channel = read.expect("a seams build takes loopback").expect("a channel is asked for");
                    assert!(channel.address.is_loopback(), "{loopback}");
                } else {
                    assert_eq!(
                        read.expect_err("a build without the seams refuses loopback"),
                        format!("gate: box payload Channel Address must not be a loopback address: {loopback}")
                    );
                }
            }
        }

        #[test]
        fn a_proofs_debug_shows_no_hex() {
            let channel = read(&channel_at("100.64.0.1"))
                .expect("the channel is read")
                .expect("a channel is asked for");

            let shown = format!("{channel:?} {:?} {:#?}", channel.box_proof, channel.pc_proof);

            assert_eq!(format!("{:?}", channel.box_proof), "Proof(..)");
            for proof in [BOX_PROOF, PC_PROOF] {
                assert!(!shown.contains(proof), "{shown}");
                assert!(!shown.to_ascii_lowercase().contains(&proof[..8]), "{shown}");
            }
            assert!(!shown.contains("17,"), "no proof byte is shown as a number: {shown}");
        }

        const DIGEST: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

        /// The `Channel` object of a put: every field well formed, the archive's length and digest included.
        fn put_channel() -> Value {
            let mut channel = channel_at("100.64.0.1");
            channel["Length"] = json!(300_001);
            channel["Sha256"] = json!(DIGEST);
            channel
        }

        /// What the put's `Channel` reader makes of a payload whose `Channel` is `channel`.
        fn read_put(channel: &Value) -> Result<Option<PutChannel>, String> {
            let payload =
                Payload::decode(&STANDARD.encode(json!({ "Channel": channel }).to_string()), PathForm::Windows).expect("the payload decodes");
            payload.put_channel()
        }

        /// The usage line the put's `Channel` reader gives for `channel`, checked to show no proof.
        fn put_refusal(channel: &Value) -> String {
            let line = read_put(channel).expect_err("the put's channel is refused");
            for proof in [BOX_PROOF, PC_PROOF] {
                assert!(!line.contains(proof), "the line shows no proof: {line}");
            }
            line
        }

        #[test]
        fn a_put_channel_carries_its_length_and_digest() {
            let put = read_put(&put_channel()).expect("the channel is read").expect("a channel is asked for");

            assert_eq!(put.length, 300_001);
            let expected: Vec<u8> = (0..32).collect();
            assert_eq!(put.sha256.to_vec(), expected);
            assert_eq!(put.channel.address, Ipv4Addr::new(100, 64, 0, 1));
            assert!(put.channel.pc_proof.matches(&[
                0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00
            ]));
            assert!(read_put(&Value::Null).expect("a null channel is no error").is_none());
        }

        #[test]
        fn a_put_channel_without_a_length_or_digest_is_a_usage_error_that_shows_no_proof() {
            for key in ["Length", "Sha256"] {
                let mut without = put_channel();
                without.as_object_mut().expect("the channel is an object").remove(key);
                assert_eq!(put_refusal(&without), format!("gate: box payload Channel lacks {key}"), "{key}");
                let mut null = put_channel();
                null[key] = Value::Null;
                assert_eq!(put_refusal(&null), format!("gate: box payload Channel lacks {key}"), "{key}");
            }
            assert_eq!(put_refusal(&channel_at("100.64.0.1")), "gate: box payload Channel lacks Length");
            for (bad, why) in [(json!("300001"), "a text"), (json!(-1), "negative"), (json!(1.5), "a fraction")] {
                let mut channel = put_channel();
                channel["Length"] = bad;
                assert_eq!(
                    put_refusal(&channel),
                    "gate: box payload Channel Length is not a whole number of bytes",
                    "{why}"
                );
            }
        }

        #[test]
        fn a_malformed_put_digest_is_a_usage_error() {
            let upper = DIGEST.to_ascii_uppercase();
            let short = &DIGEST[1..];
            let long = format!("{DIGEST}0");
            let not_hex = format!("{}g", &DIGEST[1..]);
            for bad in [upper.as_str(), short, long.as_str(), not_hex.as_str()] {
                let mut channel = put_channel();
                channel["Sha256"] = json!(bad);
                let line = put_refusal(&channel);
                assert_eq!(line, "gate: box payload Channel Sha256 is not 64 lower-case hex digits", "{bad:?}");
                assert!(!line.contains(bad), "the line shows no value: {line}");
            }
            let mut empty = put_channel();
            empty["Sha256"] = json!("");
            assert_eq!(put_refusal(&empty), "gate: box payload Channel lacks Sha256");
            let mut number = put_channel();
            number["Sha256"] = json!(7);
            assert_eq!(put_refusal(&number), "gate: box payload Channel Sha256 is not a text");
        }
    }

    #[expect(clippy::expect_used, reason = "a payload a case cannot build must fail the case loudly")]
    mod run_lines {
        use std::io;

        use base64::Engine;
        use base64::engine::general_purpose::STANDARD;
        use gate_args::{EnvRefusal, MOST_ENV_NAMES};
        use serde_json::{Value, json};

        use crate::{
            BoxKill, CpuUsed, DrainAction, IDENTITY_NAMES, LAYOUT_CHANGING, LAYOUT_SINGLE, PathForm, Payload, Refusal, WARM_READ_LIMIT,
            adjusted_line, adjusted_prefix, busy_line, checkout_done_line, checkout_prefix, checkout_start_line, cpu_line, cpu_prefix, cpu_used,
            killed_line, layout_line, layout_text, layout_text_for, names_another_layout, peak_commit_line, peak_commit_prefix, pre_restore_line,
            readies_single, refused_line, started_line, status_line, status_prefix, tools_line, warm_record_hash,
        };

        const NONCE: &str = "0123456789abcdef0123456789abcdef";

        fn payload(json: &Value) -> Payload {
            Payload::decode(&STANDARD.encode(json.to_string()), PathForm::Unix).expect("the payload decodes")
        }

        #[test]
        fn the_refusal_tags_name_each_refusal_by_its_word() {
            for (refusal, word) in [
                (Refusal::Busy, "busy"),
                (Refusal::Tools, "tools"),
                (Refusal::Layout, "layout"),
                (Refusal::Inputs, "inputs"),
                (Refusal::Sent, "sent"),
                (Refusal::Desktop, "desktop"),
                (Refusal::Replaced, "replaced"),
                (Refusal::Install, "install"),
                (Refusal::Lfs, "lfs"),
                (Refusal::Drain, "drain"),
                (Refusal::Full, "full"),
                (Refusal::Critical, "critical"),
                (Refusal::Going, "going"),
                (Refusal::Uncounted, "uncounted"),
                (Refusal::Channel, "channel"),
                (Refusal::Lock, "lock"),
                (Refusal::Wedged, "wedged"),
            ] {
                assert_eq!(refusal.word(), word);
                assert_eq!(refused_line(NONCE, refusal), format!("gate-remote-refused: {NONCE} {word}"));
            }
        }

        #[test]
        fn a_session_is_one_to_sixty_four_safe_characters_and_absent_is_none() {
            let longest = "a".repeat(64);
            for (value, expected) in [
                (json!("run-1_A"), Ok(Some("run-1_A"))),
                (json!(longest), Ok(Some(longest.as_str()))),
                (Value::Null, Ok(None)),
            ] {
                assert_eq!(payload(&json!({ "Session": value })).session(), expected, "{value}");
            }
            assert_eq!(payload(&json!({})).session(), Ok(None), "an older PC sends no Session");
            for bad in [json!(""), json!("a".repeat(65)), json!("a/b"), json!("a.b"), json!("a b"), json!("é")] {
                let asked = payload(&json!({ "Session": bad }));
                let refused = asked.session();
                assert!(
                    refused
                        .as_ref()
                        .is_err_and(|line| line.starts_with("gate: box payload Session must be 1 to 64")),
                    "{bad}: {refused:?}"
                );
            }
            assert_eq!(
                payload(&json!({ "Session": 7 })).session(),
                Err("gate: box payload Session is not a text".to_owned())
            );
        }

        #[test]
        fn the_pc_and_the_repo_are_optional_texts() {
            let both = payload(&json!({ "Pc": "desk", "Repo": "gate" }));
            assert_eq!(both.pc(), Ok(Some("desk")));
            assert_eq!(both.repo(), Ok(Some("gate")));
            for absent in [json!({}), json!({ "Pc": null, "Repo": null })] {
                let asked = payload(&absent);
                assert_eq!(asked.pc(), Ok(None), "an older PC sends no Pc: {absent}");
                assert_eq!(asked.repo(), Ok(None), "an older PC sends no Repo: {absent}");
            }
            for bad in [json!(7), json!(true), json!(["desk"]), json!({ "Name": "desk" })] {
                let asked = payload(&json!({ "Pc": bad, "Repo": bad }));
                assert_eq!(asked.pc(), Err("gate: box payload Pc is not a text".to_owned()), "{bad}");
                assert_eq!(asked.repo(), Err("gate: box payload Repo is not a text".to_owned()), "{bad}");
            }
        }

        #[test]
        fn critical_is_a_bool_that_defaults_to_false() {
            assert_eq!(payload(&json!({})).critical(), Ok(false));
            assert_eq!(payload(&json!({ "Critical": null })).critical(), Ok(false));
            assert_eq!(payload(&json!({ "Critical": true })).critical(), Ok(true));
            assert_eq!(payload(&json!({ "Critical": false })).critical(), Ok(false));
            for other in [json!("yes"), json!(1), json!([])] {
                assert_eq!(
                    payload(&json!({ "Critical": other })).critical(),
                    Err("gate: box payload Critical is not true or false".to_owned())
                );
            }
        }

        #[test]
        fn no_ticket_is_a_bool_that_defaults_to_false() {
            assert_eq!(payload(&json!({})).no_ticket(), Ok(false));
            assert_eq!(payload(&json!({ "NoTicket": null })).no_ticket(), Ok(false));
            assert_eq!(payload(&json!({ "NoTicket": true })).no_ticket(), Ok(true));
            assert_eq!(payload(&json!({ "NoTicket": false })).no_ticket(), Ok(false));
            assert_eq!(
                payload(&json!({ "NoTicket": "yes" })).no_ticket(),
                Err("gate: box payload NoTicket is not true or false".to_owned())
            );
        }

        #[test]
        fn the_drain_action_is_raise_status_or_lift() {
            for (word, action) in [
                ("raise", DrainAction::Raise),
                ("status", DrainAction::Status),
                ("lift", DrainAction::Lift),
            ] {
                assert_eq!(payload(&json!({ "Action": word })).drain_action(), Ok(action));
            }
            assert_eq!(payload(&json!({})).drain_action(), Err("gate: box payload lacks Action".to_owned()));
            assert_eq!(
                payload(&json!({ "Action": "Raise" })).drain_action(),
                Err("gate: box payload Action must be raise, status or lift: Raise".to_owned())
            );
        }

        #[test]
        fn the_kill_tags_name_each_kill_by_its_verdict_word() {
            assert_eq!(killed_line(NONCE, BoxKill::TimedOut), format!("gate-remote-killed: {NONCE} timed-out"));
            assert_eq!(killed_line(NONCE, BoxKill::Backstop), format!("gate-remote-killed: {NONCE} backstop"));
        }

        #[test]
        fn box_kill_of_names_backstop_only_for_a_backstop() {
            assert_eq!(BoxKill::of(true), BoxKill::Backstop);
            assert_eq!(BoxKill::of(true).word(), "backstop");
            assert_eq!(BoxKill::of(false), BoxKill::TimedOut);
            assert_eq!(BoxKill::of(false).word(), "timed-out");
        }

        #[test]
        fn the_start_marker_and_the_adjusted_line_carry_the_nonce() {
            assert_eq!(started_line(NONCE), format!("gate-remote-started: {NONCE}"));
            assert_eq!(adjusted_line(NONCE, 12.3456), format!("gate-remote-adjusted: {NONCE} 12.346"));
            assert_eq!(
                adjusted_line(NONCE, 0.0),
                format!("gate-remote-adjusted: {NONCE} 0.000"),
                "three decimals always"
            );
            assert!(adjusted_line(NONCE, 7.5).starts_with(&adjusted_prefix(NONCE)));
        }

        #[test]
        fn the_peak_commit_line_carries_the_nonce_and_the_whole_bytes() {
            assert_eq!(
                peak_commit_line(NONCE, 268_435_457),
                format!("gate-remote-peak-commit: {NONCE} 268435457")
            );
            assert_eq!(peak_commit_line(NONCE, 0), format!("{}0", peak_commit_prefix(NONCE)));
            assert_eq!(
                peak_commit_line(NONCE, u64::MAX),
                format!("gate-remote-peak-commit: {NONCE} 18446744073709551615")
            );
        }

        #[test]
        fn the_cpu_line_carries_the_nonce_and_reads_back_as_the_same_figure() {
            let compiled = CpuUsed {
                user: 38_020_001,
                system: 3_260_000,
                processes: 37,
                at_least: false,
            };
            assert_eq!(cpu_line(NONCE, &compiled), format!("gate-remote-cpu: {NONCE} 38020001 3260000 37 exact"));
            let sampled = CpuUsed { at_least: true, ..compiled };
            assert_eq!(cpu_line(NONCE, &sampled), format!("gate-remote-cpu: {NONCE} 38020001 3260000 37 least"));
            let none = CpuUsed::of_ticks(9, 0, 0, false);
            let most = CpuUsed {
                user: u64::MAX,
                system: u64::MAX,
                processes: u32::MAX,
                at_least: true,
            };
            for used in [compiled, sampled, none, most] {
                let line = cpu_line(NONCE, &used);
                let read = line.strip_prefix(&cpu_prefix(NONCE)).and_then(cpu_used);
                assert_eq!(read, Some(used), "{line}");
            }
        }

        #[test]
        fn a_malformed_cpu_line_gives_no_figure() {
            assert!(cpu_used("1 2 3 exact").is_some(), "a well-formed one does");
            for text in [
                "",
                "1 2 3",
                "1 2 3 ",
                "1 2 exact",
                "1 2 3 4 exact",
                "1 2 3 exact ",
                " 1 2 3 exact",
                "1  2 3 exact",
                "1 2 3\texact",
                "1 2 3 Exact",
                "1 2 3 about",
                "+1 2 3 exact",
                "-1 2 3 exact",
                "1 2.0 3 exact",
                "1 2 0x3 exact",
                "\u{0661} 2 3 exact",
                "18446744073709551616 2 3 exact",
                "1 18446744073709551616 3 exact",
                "1 2 4294967296 exact",
            ] {
                assert_eq!(cpu_used(text), None, "{text:?}");
            }
        }

        #[test]
        fn the_status_line_carries_the_nonce_and_the_whole_unsigned_code() {
            assert_eq!(status_line(NONCE, 0), format!("gate-remote-status: {NONCE} 0"));
            assert_eq!(
                status_line(NONCE, 3_221_225_477),
                format!("gate-remote-status: {NONCE} 3221225477"),
                "a crash code whole, unsigned"
            );
            assert_eq!(status_line(NONCE, u32::MAX), format!("gate-remote-status: {NONCE} 4294967295"));
            assert_eq!(status_line(NONCE, 256), format!("{}256", status_prefix(NONCE)));
        }

        #[test]
        fn the_checkout_lines_carry_the_nonce_and_three_decimal_seconds() {
            assert_eq!(checkout_start_line(NONCE), format!("gate-remote-checkout: {NONCE} start"));
            assert_eq!(checkout_done_line(NONCE, 12.3456), format!("gate-remote-checkout: {NONCE} done 12.346"));
            assert_eq!(
                checkout_done_line(NONCE, 0.0),
                format!("gate-remote-checkout: {NONCE} done 0.000"),
                "three decimals always"
            );
            assert_eq!(checkout_prefix(NONCE), format!("gate-remote-checkout: {NONCE} "));
            assert!(checkout_done_line(NONCE, 7.5).starts_with(&checkout_prefix(NONCE)));
        }

        #[test]
        fn the_human_lines_after_a_tag_name_the_work_folder_or_repo() {
            assert_eq!(busy_line("repo-0123abcd"), "gate: remote work folder repo-0123abcd is busy");
            assert_eq!(
                tools_line("repo-0123abcd"),
                "gate: remote work folder repo-0123abcd could not restore its dotnet tools"
            );
            assert_eq!(
                layout_line("app", "the folder is held"),
                "gate: not routed: the builder could not clear app's work folder: the folder is held"
            );
        }

        #[test]
        fn the_pre_restore_line_after_a_tag_names_the_work_folder_and_the_framework_override() {
            assert_eq!(
                pre_restore_line("repo-0123abcd"),
                "gate: remote work folder repo-0123abcd could not restore its framework override"
            );
        }

        /// A good warm record: 64 lower-case hex digits.
        const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

        #[test]
        fn a_warm_record_is_exactly_64_lower_case_hex_digits() {
            assert_eq!(warm_record_hash(HASH.as_bytes()), Some(HASH.to_owned()));
            for bad in [
                format!("{HASH}\n"),
                format!("{HASH}\r\n"),
                HASH.to_uppercase(),
                HASH[1..].to_owned(),
                format!("{HASH}0"),
                format!("{HASH}\n\n"),
                format!(" {HASH}"),
                String::new(),
            ] {
                assert_eq!(warm_record_hash(bad.as_bytes()), None, "{bad:?}");
            }
            assert_eq!(warm_record_hash(&[0xff; 64]), None, "not UTF-8");
            assert_eq!(WARM_READ_LIMIT, 65, "one past a hash");
        }

        #[test]
        fn the_layout_text_orders_the_siblings_ignoring_case() {
            assert_eq!(layout_text(None, Vec::new()), "single");
            assert_eq!(layout_text(Some("app"), vec!["lib", "Core", "b"]), "pair app b Core lib");
            assert_eq!(
                layout_text(Some("app"), Vec::new()),
                "pair app ",
                "zero siblings leave the trailing space"
            );
            assert_eq!(LAYOUT_SINGLE, "single");
            assert_eq!(LAYOUT_CHANGING, "changing");
        }

        /// A pair's layout text is [`layout_text`]'s for its leaf and its siblings' names, the siblings sorted without
        /// regard to ASCII case; no pair is a single tree's.
        #[test]
        #[expect(clippy::expect_used, reason = "a payload the case cannot build must fail the case loudly")]
        fn a_pair_s_layout_text_is_the_shared_rule_s_text() {
            let pair = payload(&json!({
                "Key": "app-1a2b3c4d",
                "Work": "/g/work/app-1a2b3c4d",
                "Bare": "/g/app.git",
                "Pair": {"Leaf": "app", "Siblings": ["tools", "lib"]},
            }))
            .pair()
            .expect("the pair payload decodes")
            .expect("it names a pair");
            assert_eq!(layout_text_for(Some(&pair)), "pair app lib tools");
            assert_eq!(layout_text_for(None), "single");
        }

        #[test]
        fn a_layout_record_names_another_layout_unless_it_is_the_wanted_one() {
            assert!(!names_another_layout(&Ok(None), "single"), "no record is a single layout's");
            assert!(!names_another_layout(&Ok(None), "SINGLE"), "the single layout in any case");
            assert!(names_another_layout(&Ok(None), "pair app lib"), "a pair's first run");
            assert!(!names_another_layout(&Ok(Some("SINGLE".to_owned())), "single"), "any case");
            assert!(names_another_layout(&Ok(Some("pair app lib".to_owned())), "single"));
            assert!(names_another_layout(&Err(io::Error::other("unreadable")), "single"));
        }

        #[test]
        fn only_a_missing_or_single_layout_record_readies_the_tree() {
            assert!(readies_single(&Ok(None)));
            assert!(readies_single(&Ok(Some("Single".to_owned()))));
            assert!(!readies_single(&Ok(Some("pair app lib".to_owned()))));
            assert!(!readies_single(&Ok(Some("changing".to_owned()))));
            assert!(!readies_single(&Err(io::Error::other("unreadable"))));
        }

        #[test]
        fn an_identity_sets_only_the_git_author_and_committer_names() {
            assert_eq!(payload(&json!({})).identity(), Ok(Vec::new()), "no Identity sets nothing");
            let all: serde_json::Map<String, Value> = IDENTITY_NAMES.iter().map(|name| ((*name).to_owned(), json!("x"))).collect();
            assert_eq!(payload(&json!({ "Identity": all })).identity().map(|pairs| pairs.len()), Ok(6));
            assert_eq!(
                payload(&json!({ "Identity": { "GIT_DIR\n": "/x" } })).identity(),
                Err(r"gate: box payload Identity may set only GIT_AUTHOR_* and GIT_COMMITTER_* names: GIT_DIR\n".to_owned())
            );
            assert_eq!(
                payload(&json!({ "Identity": { "GIT_AUTHOR_NAME": "a\u{0}b" } })).identity(),
                Err("gate: box payload Identity GIT_AUTHOR_NAME holds a NUL".to_owned())
            );
        }

        /// A refused name shows its first 200 characters with `…` after them, then escapes it: a backslash, a quote, a
        /// control character or an invisible mark cannot make one name read as another. Shortened before it is
        /// escaped, as the payload's other refusals are.
        #[test]
        fn a_refused_payload_name_is_escaped_and_capped() {
            let name = format!("a\\b'c\"d\u{1}e\u{200b}{}", "x".repeat(250));
            let escaped = r#"a\\b\'c\"d\u{1}e\u{200b}"#;
            let shown = format!("{escaped}{}…", "x".repeat(190));
            let identity: serde_json::Map<String, Value> = [(name, json!("/x"))].into_iter().collect();
            assert_eq!(
                payload(&json!({ "Identity": identity })).identity(),
                Err(format!(
                    "gate: box payload Identity may set only GIT_AUTHOR_* and GIT_COMMITTER_* names: {shown}"
                ))
            );
        }

        #[test]
        fn a_caller_env_keeps_an_appdata_folder_of_the_run_s_own() {
            for folder in [r"D:\w\k\profile", "/w/k/profile"] {
                assert_eq!(
                    payload(&json!({ "Env": { "APPDATA": folder } })).caller_env(),
                    Ok(vec![("APPDATA".to_owned(), folder.to_owned())])
                );
            }
        }

        #[test]
        fn a_caller_env_is_kept_unless_a_pair_is_refused() {
            assert_eq!(payload(&json!({})).caller_env(), Ok(Vec::new()), "no Env sets nothing");
            assert_eq!(
                payload(&json!({ "Env": { "FOO": "1", "BAR": "two" } })).caller_env(),
                Ok(vec![("FOO".to_owned(), "1".to_owned()), ("BAR".to_owned(), "two".to_owned())])
            );
            assert_eq!(
                payload(&json!({ "Env": { "GATE_X": "1" } })).caller_env(),
                Err(EnvRefusal::GateName.box_line("GATE_X"))
            );
            assert_eq!(
                payload(&json!({ "Env": { "Foo": "1", "FOO": "2" } })).caller_env(),
                Err(EnvRefusal::Twice.box_line("FOO"))
            );
            let over: serde_json::Map<String, Value> = (0..=MOST_ENV_NAMES).map(|n| (format!("V{n}"), json!("1"))).collect();
            assert_eq!(payload(&json!({ "Env": over })).caller_env(), Err(EnvRefusal::OverCap.box_line("")));
        }
    }

    #[test]
    fn a_build_id_follows_the_package_version() {
        assert_eq!(
            version_text(Some("0123456789ab-dirty.89abcdef")),
            format!("{}+0123456789ab-dirty.89abcdef", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn an_empty_build_id_is_dev() {
        assert_eq!(version_text(Some("")), format!("{}+dev", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn no_build_id_is_dev() {
        assert_eq!(version_text(None), format!("{}+dev", env!("CARGO_PKG_VERSION")));
    }

    /// A build with the test seams says so at the end of its version, and one without them never does, so a seams build
    /// is another version from the clean build it may be installed beside.
    #[test]
    fn the_version_names_the_seams_only_a_build_with_them_has() {
        let version = super::build_version();

        if cfg!(feature = "test-seams") {
            assert!(version.ends_with("+seams"), "a seams build says so: {version}");
        } else {
            assert!(!version.contains("seams"), "a build without the seams never says so: {version}");
        }
    }

    /// `git-lfs version` answers `git-lfs/<x.y.z> (...)`; the version is the one after the slash, never the go or git
    /// version in the parentheses.
    #[test]
    fn git_lfs_version_is_read_from_its_slash_line() {
        assert_eq!(
            version_of("git-lfs/3.8.0 (GitHub; windows amd64; go 1.24.4; git 2d2b1a8c)\n", ""),
            Some("3.8.0".to_owned())
        );
        assert_eq!(
            version_of("git-lfs/3.7.1-rc1 (GitHub; windows arm64; go 1.24.2)\r\n", ""),
            Some("3.7.1".to_owned())
        );
    }

    #[test]
    fn the_version_is_the_first_dotted_number_after_an_optional_v() {
        for (text, version) in [
            ("rustc 1.99.0 (b940084d7 2026-09-28)", "1.99.0"),
            ("v24.19.0", "24.19.0"),
            ("12.5.1", "12.5.1"),
            ("PowerShell 7.6.6", "7.6.6"),
            ("ffmpeg version 9.0.2-full_build-www.gyan.dev Copyright (c) 2000-2026", "9.0.2"),
            ("cargo-nextest 0.9.100 (abc 2026-01-01)", "0.9.100"),
            ("cargo-nextest 0.9.148 (cd1d6d546 2026-10-07)", "0.9.148"),
            ("10.12", "10.12"),
            ("tool 1.2.3.4", "1.2.3"),
            ("tool 1.2.", "1.2"),
            ("tool 1234567890.1", "1234567890.1"),
        ] {
            assert_eq!(first_version(text).as_deref(), Some(version), "{text:?}");
        }
    }

    #[test]
    fn text_with_no_dotted_number_has_no_version() {
        for text in [
            "ffmpeg version N-112345-gabcdef",
            "",
            "24",
            "x1.2 rev2.3",
            "abc1.2.3",
            "1..2",
            "release 7.",
        ] {
            assert_eq!(first_version(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_number_of_more_than_ten_digits_is_no_readable_version() {
        for text in [
            "tool 12345678901.2",
            "tool 1.12345678901",
            "tool 1.2.3.12345678901",
            "v99999999999.0 then 1.2.3",
        ] {
            assert_eq!(first_version(text), None, "{text:?}");
        }
    }

    #[test]
    fn only_the_first_line_of_the_chosen_stream_is_read() {
        let gyan = "ffmpeg version 9.0.2-full_build-www.gyan.dev Copyright (c) 2000-2026\r\nbuilt with gcc 14.2.0\r\n";
        assert_eq!(version_of(gyan, "").as_deref(), Some("9.0.2"));
        let git_build = "ffmpeg version N-117456-gabc Copyright (c) 2000-2026\r\nbuilt with gcc 14.2.0\r\n";
        assert_eq!(version_of(git_build, ""), None, "the compiler's version is not the tool's");
        assert_eq!(version_of("\r\n  \r\nv24.19.0\r\n", "").as_deref(), Some("24.19.0"), "blank lines first");
        assert_eq!(
            version_of(" \r\n", "PowerShell 7.6.6\r\n").as_deref(),
            Some("7.6.6"),
            "stderr when stdout is blank"
        );
        assert_eq!(
            version_of("no version here\r\n", "7.6.6\r\n"),
            None,
            "stderr is not read when stdout has text"
        );
    }

    fn decoded(json: &str) -> Result<Payload, String> {
        Payload::decode(&STANDARD.encode(json), PathForm::Windows)
    }

    fn text(json: &str, key: &str) -> Result<String, String> {
        decoded(json).and_then(|payload| payload.text(key).map(str::to_owned))
    }

    /// What the `GodotVersion` reader makes of the payload whose `GodotVersion` is `version`.
    fn godot_version_of(version: &str) -> Result<Option<String>, String> {
        decoded(&json!({ "GodotVersion": version }).to_string()).and_then(|payload| payload.godot_version().map(|read| read.map(str::to_owned)))
    }

    /// `GodotVersion` is three parts of at most ten digits each, none with a leading zero but a part that is `0`, the
    /// one spelling an install's folder is named.
    #[test]
    fn a_godot_version_is_three_canonical_parts_of_at_most_ten_digits() {
        for version in ["4.7.2", "0.0.0", "4.0.10", "9999999999.0.1"] {
            assert_eq!(godot_version_of(version), Ok(Some(version.to_owned())), "{version}");
        }
        for version in ["04.7.2", "4.07.2", "4.7.00", "4.7.02", "99999999999.0.1", "4.7.12345678901"] {
            assert_eq!(
                godot_version_of(version),
                Err(format!("gate: box payload GodotVersion is not a version: '{version}'")),
                "{version}"
            );
        }
    }

    /// `LfsDigest` is 64 lower-case hex digits, as `InputsDigest` is; absent or null is none.
    #[test]
    fn an_lfs_digest_is_64_lower_case_hex_digits() {
        let lfs_digest_of = |value: serde_json::Value| {
            decoded(&json!({ "LfsDigest": value }).to_string()).and_then(|payload| payload.lfs_digest().map(|read| read.map(str::to_owned)))
        };
        let good = "0a".repeat(32);
        assert_eq!(lfs_digest_of(json!(good)), Ok(Some(good.clone())));
        assert_eq!(lfs_digest_of(serde_json::Value::Null), Ok(None), "null is none");
        assert_eq!(
            decoded("{}").and_then(|payload| payload.lfs_digest().map(|read| read.map(str::to_owned))),
            Ok(None)
        );
        for bad in [json!(good.to_uppercase()), json!(&good[..63]), json!(format!("{good}0")), json!(12)] {
            let shown = bad.as_str().map_or_else(|| bad.to_string(), str::to_owned);
            assert_eq!(
                lfs_digest_of(bad),
                Err(format!("gate: box payload LfsDigest is not 64 lower-case hex digits: {shown}")),
                "{shown}"
            );
        }
    }

    /// What the `UnrealVersion` reader makes of the payload whose `UnrealVersion` is `version`.
    fn unreal_version_of(version: &serde_json::Value) -> Result<Option<String>, String> {
        decoded(&json!({ "UnrealVersion": version }).to_string()).and_then(|payload| payload.unreal_version().map(|read| read.map(str::to_owned)))
    }

    /// `UnrealVersion` is read as `GodotVersion` is, with its own key in the refusal, and a null one is none.
    #[test]
    fn an_unreal_version_is_three_canonical_parts_of_at_most_ten_digits() {
        for version in ["5.8.0", "0.0.0", "5.10.3", "9999999999.0.1"] {
            assert_eq!(unreal_version_of(&json!(version)), Ok(Some(version.to_owned())), "{version}");
        }
        for version in ["05.8.0", "5.08.0", "5.8.00", "5.8", "99999999999.0.1", "5.8.12345678901"] {
            assert_eq!(
                unreal_version_of(&json!(version)),
                Err(format!("gate: box payload UnrealVersion is not a version: '{version}'")),
                "{version}"
            );
        }
        assert_eq!(unreal_version_of(&serde_json::Value::Null), Ok(None));
        assert_eq!(
            decoded("{}").and_then(|payload| payload.unreal_version().map(|read| read.is_none())),
            Ok(true)
        );
    }

    /// What the `BlenderVersion` reader makes of the payload whose `BlenderVersion` is `version`.
    fn blender_version_of(version: &serde_json::Value) -> Result<Option<String>, String> {
        decoded(&json!({ "BlenderVersion": version }).to_string()).and_then(|payload| payload.blender_version().map(|read| read.map(str::to_owned)))
    }

    /// `BlenderVersion` is read as `UnrealVersion` is, with its own key in the refusal, and a null one is none.
    #[test]
    fn a_blender_version_is_read_like_an_unreal_version() {
        for version in ["5.2.2", "0.0.0", "5.10.3", "9999999999.0.1"] {
            assert_eq!(blender_version_of(&json!(version)), Ok(Some(version.to_owned())), "{version}");
        }
        for version in ["05.2.2", "5.02.2", "5.2.00", "5.2", "99999999999.0.1", "5.2.12345678901"] {
            assert_eq!(
                blender_version_of(&json!(version)),
                Err(format!("gate: box payload BlenderVersion is not a version: '{version}'")),
                "{version}"
            );
        }
        assert_eq!(blender_version_of(&serde_json::Value::Null), Ok(None));
        assert_eq!(
            decoded("{}").and_then(|payload| payload.blender_version().map(|read| read.is_none())),
            Ok(true)
        );
    }

    #[test]
    fn blender_folder_version_reads_a_prefixed_minor_folder() {
        assert_eq!(blender_folder_version("Blender 5.2"), Some("5.2"));
    }

    #[test]
    fn blender_folder_version_reads_a_bare_version_folder() {
        assert_eq!(blender_folder_version("5.2.2"), Some("5.2.2"));
    }

    #[test]
    fn blender_folder_version_refuses_a_folder_with_no_version() {
        assert_eq!(blender_folder_version("Blender"), None);
    }

    #[test]
    fn blender_folder_version_refuses_a_part_that_is_not_digits() {
        assert_eq!(blender_folder_version("5.x"), None);
    }

    #[test]
    fn blender_folder_version_refuses_a_label_after_the_version() {
        assert_eq!(blender_folder_version("Blender 5.2 LTS"), None);
    }

    #[test]
    fn blender_folder_version_refuses_two_spaces_after_the_prefix() {
        assert_eq!(blender_folder_version("Blender  5.2"), None);
    }

    #[test]
    fn blender_folder_version_refuses_a_part_past_the_digit_cap() {
        assert_eq!(blender_folder_version("Blender 99999999999999999999.2"), None);
    }

    #[test]
    fn a_minor_folder_meets_each_patch_of_its_minor() {
        assert!(version_meets("5.2", "5.2.2"));
    }

    #[test]
    fn a_full_folder_meets_its_own_version() {
        assert!(version_meets("5.2.2", "5.2.2"));
    }

    #[test]
    fn a_full_folder_does_not_meet_another_patch() {
        assert!(!version_meets("5.2.2", "5.2.3"));
    }

    #[test]
    fn a_minor_folder_does_not_meet_another_minor() {
        assert!(!version_meets("5.3", "5.2.2"));
    }

    #[test]
    fn a_major_folder_meets_each_version_of_its_major() {
        assert!(version_meets("5", "5.2.2"));
    }

    /// What the `EngineEnv` reader makes of the payload whose `EngineEnv` is `engine_env`.
    fn engine_env_of(engine_env: &serde_json::Value) -> Result<Vec<(String, EngineKind)>, String> {
        decoded(&json!({ "EngineEnv": engine_env }).to_string()).and_then(|payload| payload.engine_env())
    }

    #[test]
    fn engine_env_names_are_read_in_order_and_none_when_absent_or_null() {
        assert_eq!(
            engine_env_of(&json!({ "UE_MCP_TEST_ENGINE_ROOT": "unreal", "OTHER_ROOT": "unreal" })),
            Ok(vec![
                ("UE_MCP_TEST_ENGINE_ROOT".to_owned(), EngineKind::Unreal),
                ("OTHER_ROOT".to_owned(), EngineKind::Unreal)
            ])
        );
        assert_eq!(engine_env_of(&serde_json::Value::Null), Ok(Vec::new()));
        assert_eq!(decoded("{}").and_then(|payload| payload.engine_env()), Ok(Vec::new()));
    }

    #[test]
    fn a_blender_engine_env_name_is_read_with_its_kind() {
        assert_eq!(engine_env_of(&json!({ "A": "blender" })), Ok(vec![("A".to_owned(), EngineKind::Blender)]));
    }

    #[test]
    fn a_malformed_engine_env_is_refused() {
        for bad in [json!(["UE_MCP_TEST_ENGINE_ROOT"]), json!("unreal"), json!({ "A": 1 })] {
            assert_eq!(
                engine_env_of(&bad),
                Err("gate: box payload EngineEnv is not an object of texts".to_owned()),
                "{bad}"
            );
        }
        assert_eq!(
            engine_env_of(&json!({ "A": "maya" })),
            Err("gate: box payload EngineEnv gives A a value other than \"unreal\" or \"blender\": 'maya'".to_owned())
        );
        assert_eq!(
            engine_env_of(&json!({ "A": "godot\n" })),
            Err("gate: box payload EngineEnv gives A a value other than \"unreal\" or \"blender\": 'godot\\n'".to_owned())
        );
        assert_eq!(
            engine_env_of(&json!({ "Engine_Root": "unreal", "ENGINE_ROOT": "unreal" })),
            Err("gate: box payload EngineEnv names ENGINE_ROOT twice".to_owned())
        );
        assert_eq!(
            engine_env_of(&json!({ "UE_ROOT": "godot" })),
            Err("gate: box payload EngineEnv sets UE_ROOT, a name the gate sets or refuses".to_owned()),
            "a refused name is named before its value, as the PC does"
        );
    }

    /// `EngineEnv` and `Env` share `Env`'s cap of 64 names or 32 KiB, counted before any pair is read.
    #[test]
    fn engine_env_over_the_cap_it_shares_with_env_is_refused() {
        let over = "gate: box payload EngineEnv is over its cap of 64 names or 32 KiB".to_owned();
        let named =
            |count: usize| -> serde_json::Map<String, serde_json::Value> { (0..count).map(|at| (format!("N{at}"), json!("unreal"))).collect() };
        let read = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.engine_env());

        assert_eq!(read(json!({ "EngineEnv": named(64) })).map(|names| names.len()), Ok(64));
        assert_eq!(read(json!({ "EngineEnv": named(65) })), Err(over.clone()));
        assert_eq!(
            read(json!({ "EngineEnv": named(60), "Env": { "A": "1", "B": "2", "C": "3", "D": "4", "E": "5" } })),
            Err(over.clone())
        );
        let long = "N".repeat(32 * 1024);
        assert_eq!(read(json!({ "EngineEnv": { long: "unreal" } })), Err(over), "over the bytes");
    }

    #[test]
    fn an_engine_env_name_the_gate_refuses_is_refused() {
        for name in [
            "UE_ROOT",
            "GODOT_PATH",
            "GATE_X",
            "PATH",
            "TMPDIR",
            "A=B",
            "GIT_WORK_TREE",
            "git_dir",
            "A-B",
            "1A",
            "",
        ] {
            assert_eq!(
                engine_env_of(&json!({ name: "unreal" })),
                Err(format!("gate: box payload EngineEnv sets {name}, a name the gate sets or refuses")),
                "{name}"
            );
        }
        assert_eq!(
            engine_env_of(&json!({ "BAD\u{1}": "unreal" })),
            Err("gate: box payload EngineEnv sets BAD\\u{1}, a name the gate sets or refuses".to_owned()),
            "a forged name is escaped"
        );
    }

    const NOT_BASE64_JSON: &str = "gate: box payload is not base64 JSON: ";

    /// Checks `refused` is the not-base64-JSON line with a reason after its prefix; the reason's wording is the
    /// decoder's own.
    fn assert_names_a_reason(refused: Result<Payload, String>, what: &str) {
        let line = refused.err();
        assert!(
            line.as_deref()
                .is_some_and(|line| line.len() > NOT_BASE64_JSON.len() && line.starts_with(NOT_BASE64_JSON)),
            "{what}: a reason follows the prefix, got {line:?}"
        );
    }

    #[test]
    fn a_word_that_is_not_base64_json_names_why() {
        assert_names_a_reason(Payload::decode("not base64", PathForm::Windows), "not base64");
        assert_names_a_reason(Payload::decode(&STANDARD.encode([0xFF, 0xFE]), PathForm::Windows), "not UTF-8");
        assert_names_a_reason(decoded("{\"Work\":"), "not JSON");
        let unpadded = STANDARD.encode("{}").trim_end_matches('=').to_owned();
        assert_names_a_reason(Payload::decode(&unpadded, PathForm::Windows), "the standard engine wants the padding");
        assert_eq!(
            decoded("[\"Work\"]").err(),
            Some("gate: box payload is not base64 JSON: the JSON is not an object".to_owned())
        );
    }

    fn path(value: &str) -> Result<String, String> {
        decoded(&json!({ "Work": value }).to_string()).and_then(|payload| payload.path("Work").map(str::to_owned))
    }

    #[test]
    fn a_path_is_absolute_on_a_drive_with_no_control_character() {
        for good in [r"C:\w", "c:/w", r"X:\dev\a b\k.git"] {
            assert_eq!(path(good), Ok(good.to_owned()), "{good}");
        }
        for bad in [
            "w",
            r"remote\k",
            r"\w",
            "C:w",
            "C:",
            r"\\server\share\w",
            r"\\?\C:\w",
            "//server/share/w",
            "-bare",
            "--upload-pack=C:/x",
            "C:\\w\nx",
            "C:\\w\u{1}",
            "C:\\w\u{1f}",
            "1:\\w",
        ] {
            assert_eq!(
                path(bad),
                Err(format!("gate: box payload Work is not an absolute path on a drive: {bad:?}")),
                "{bad:?}"
            );
        }
        assert_eq!(path(""), Err("gate: box payload lacks Work".to_owned()), "an empty path is lacking");
    }

    #[test]
    fn a_missing_empty_or_non_text_key_is_lacking_and_other_keys_are_ignored() {
        let json = r#"{"Bare":"C:\\b.git","Work":"C:\\w","Job":"j","Unknown":[1]}"#;
        assert_eq!(text(json, "Bare"), Ok(r"C:\b.git".to_owned()));
        assert_eq!(text(json, "Work"), Ok(r"C:\w".to_owned()));
        assert_eq!(text(r#"{"Bare":"b"}"#, "Work"), Err("gate: box payload lacks Work".to_owned()));
        assert_eq!(text(r#"{"Work":"w"}"#, "Bare"), Err("gate: box payload lacks Bare".to_owned()));
        assert_eq!(text(r#"{"Work":""}"#, "Work"), Err("gate: box payload lacks Work".to_owned()));
        assert_eq!(text(r#"{"Work":3}"#, "Work"), Err("gate: box payload lacks Work".to_owned()));
        assert_eq!(
            text(r#"{"work":"w"}"#, "Work"),
            Err("gate: box payload lacks Work".to_owned()),
            "names are exact"
        );
    }

    /// A good warm-up hash: 64 lower-case hex digits.
    const WARM_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// The commands of the JSON `json` and its warm hash, or the line refusing them.
    fn commands(json: &serde_json::Value) -> Result<(Vec<Vec<String>>, Option<String>), String> {
        decoded(&json.to_string()).and_then(|payload| payload.commands().map(|commands| (commands.words, commands.warm_hash.map(str::to_owned))))
    }

    /// The words of `commands` as owned lists.
    fn owned(commands: &[&[&str]]) -> Vec<Vec<String>> {
        commands
            .iter()
            .map(|words| words.iter().map(|word| (*word).to_owned()).collect())
            .collect()
    }

    #[test]
    fn a_run_payload_runs_its_one_command() {
        assert_eq!(
            commands(&json!({"Command": ["dotnet", "build"], "WarmHash": WARM_HASH})),
            Ok((owned(&[&["dotnet", "build"]]), None)),
            "a WarmHash beside a Command is ignored"
        );
        assert_eq!(commands(&json!({})), Err("gate: box payload lacks Command".to_owned()));
        assert_eq!(
            commands(&json!({"WarmCommands": null})),
            Err("gate: box payload lacks Command".to_owned()),
            "a null WarmCommands is not set"
        );
    }

    #[test]
    fn a_warm_payload_reads_its_commands_and_hash() {
        let json = json!({
            "WarmCommands": [["dotnet", "restore"], ["dotnet", "build", "-c", "Release"]],
            "WarmHash": WARM_HASH,
            "Command": null,
            "Outputs": [],
            "OutputsFull": false,
            "Timeout": 1800,
        });
        assert_eq!(
            commands(&json),
            Ok((
                owned(&[&["dotnet", "restore"], &["dotnet", "build", "-c", "Release"]]),
                Some(WARM_HASH.to_owned())
            ))
        );
        let eight: Vec<Vec<&str>> = (0..8).map(|_| vec!["x"]).collect();
        assert!(
            commands(&json!({"WarmCommands": eight, "WarmHash": WARM_HASH, "Timeout": 1})).is_ok(),
            "8 commands are allowed"
        );
    }

    #[test]
    fn a_warm_payload_without_a_timeout_is_refused() {
        for json in [
            json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH}),
            json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH, "Timeout": null}),
        ] {
            assert_eq!(commands(&json), Err("gate: box payload lacks Timeout".to_owned()), "{json}");
        }
        assert_eq!(
            commands(&json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH, "Timeout": 0})),
            Err("gate: box payload Timeout is not a whole number of seconds".to_owned()),
            "a bad Timeout keeps its own line"
        );
    }

    #[test]
    fn a_warm_payload_that_also_sets_command_is_refused() {
        for command in [json!(["x"]), json!([]), json!("x")] {
            assert_eq!(
                commands(&json!({"Command": command, "WarmCommands": [["x"]], "WarmHash": WARM_HASH})),
                Err("gate: box payload sets both Command and WarmCommands".to_owned()),
                "{command}"
            );
        }
    }

    #[test]
    fn a_warm_payload_without_a_warm_hash_is_refused() {
        for json in [json!({"WarmCommands": [["x"]]}), json!({"WarmCommands": [["x"]], "WarmHash": null})] {
            assert_eq!(commands(&json), Err("gate: box payload lacks WarmHash".to_owned()), "{json}");
        }
    }

    #[test]
    fn a_warm_payload_that_asks_for_outputs_is_refused() {
        for json in [
            json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH, "Outputs": ["bin/**"]}),
            json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH, "OutputsFull": true}),
            json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH, "OutputsWritten": true}),
            json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH, "FailureOutputs": ["dumps/*.dmp"]}),
        ] {
            assert_eq!(commands(&json), Err("gate: box payload asks a warm-up for outputs".to_owned()), "{json}");
        }
    }

    #[test]
    fn a_warm_payload_that_asks_for_a_pre_restore_is_refused() {
        let warmed = |words: serde_json::Value| json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH, "Timeout": 1, "PreRestore": words});
        assert_eq!(
            commands(&warmed(json!(["restore", "p.csproj"]))),
            Err("gate: box payload asks a warm-up for PreRestore".to_owned())
        );
        assert!(commands(&warmed(json!(null))).is_ok(), "a null PreRestore is not set");
    }

    #[test]
    fn a_warm_payload_that_asks_for_env_is_refused() {
        let warmed = |env: serde_json::Value| json!({"WarmCommands": [["x"]], "WarmHash": WARM_HASH, "Timeout": 1, "Env": env});
        for env in [json!({"NuGetAudit": "false"}), json!({})] {
            assert_eq!(commands(&warmed(env)), Err("gate: box payload asks a warm-up for Env".to_owned()));
        }
        assert!(commands(&warmed(json!(null))).is_ok(), "a null Env is not set");
    }

    #[test]
    fn warm_commands_must_be_1_to_8_non_empty_lists_of_non_empty_texts() {
        let nine: Vec<Vec<&str>> = (0..9).map(|_| vec!["x"]).collect();
        for bad in [
            json!([]),
            json!(nine),
            json!([[]]),
            json!([["x"], []]),
            json!([[""]]),
            json!([["x", 3]]),
            json!(["x"]),
            json!("x"),
            json!({"a": ["x"]}),
        ] {
            assert_eq!(
                commands(&json!({"WarmCommands": bad, "WarmHash": WARM_HASH})),
                Err("gate: box payload WarmCommands is not a list of 1 to 8 commands, each a non-empty list of non-empty texts".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_warm_hash_must_be_64_lower_case_hex_digits() {
        let upper = WARM_HASH.to_uppercase();
        let short = &WARM_HASH[..63];
        let newline = format!("{WARM_HASH}\n");
        for (bad, shown) in [
            (json!(upper), upper.clone()),
            (json!(short), short.to_owned()),
            (json!(newline), format!("{WARM_HASH}\\n")),
            (json!(""), String::new()),
            (json!(7), "7".to_owned()),
        ] {
            assert_eq!(
                commands(&json!({"WarmCommands": [["x"]], "WarmHash": bad})),
                Err(format!("gate: box payload WarmHash is not 64 lower-case hex digits: {shown}")),
                "{bad}"
            );
        }
    }

    /// The run's snapshot of the JSON `json`: its text, or the line refusing it.
    fn snapshot(json: &str) -> Result<String, String> {
        decoded(json).and_then(|payload| payload.snapshot().map(str::to_owned))
    }

    /// The refusal line a snapshot value is shown in.
    fn refusing(value: &str) -> String {
        format!("gate: remote run payload's Snapshot '{value}' is not a 40-hex commit sha")
    }

    #[test]
    fn a_snapshot_is_exactly_40_lowercase_hex_digits() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            snapshot(&format!(r#"{{"Snapshot":"{sha}"}}"#)),
            Ok(sha.to_owned()),
            "40 lowercase hex digits"
        );
        assert_eq!(
            snapshot(&format!(r#"{{"Snapshot":"{sha}\n"}}"#)),
            Err(refusing(&format!("{sha}\\n"))),
            "a line end after the sha is not allowed"
        );
        assert_eq!(
            snapshot(&format!(r#"{{"Snapshot":"{sha}0"}}"#)),
            Err(refusing(&format!("{sha}0"))),
            "41 of them"
        );
        let dashes = "-".repeat(40);
        assert_eq!(snapshot(&format!(r#"{{"Snapshot":"{dashes}"}}"#)), Err(refusing(&dashes)), "40 non-hex");
        let gees = "g".repeat(40);
        assert_eq!(snapshot(&format!(r#"{{"Snapshot":"{gees}"}}"#)), Err(refusing(&gees)), "a non-hex letter");
        assert_eq!(snapshot(r#"{"Snapshot":""}"#), Err(refusing("")), "the empty string");
        assert_eq!(snapshot(r#"{"Snapshot":null}"#), Err(refusing("")), "null shows nothing");
    }

    #[test]
    fn a_snapshot_that_is_not_a_string_is_shown_as_its_compact_json() {
        assert_eq!(snapshot(r#"{"Snapshot":3}"#), Err(refusing("3")), "a number");
        assert_eq!(snapshot(r#"{"Snapshot":true}"#), Err(refusing("true")), "a boolean");
        assert_eq!(snapshot(r#"{"Snapshot":["x"]}"#), Err(refusing(r#"["x"]"#)), "an array");
        assert_eq!(snapshot(r#"{"Snapshot":{"a":1}}"#), Err(refusing(r#"{"a":1}"#)), "an object");
    }

    #[test]
    fn a_snapshot_line_escapes_every_control_character() {
        // ESC, CR, LF, DEL and U+009B, in a string value and in a non-string one.
        let controls = "\u{1b}\r\n\u{7f}\u{9b}";
        assert_eq!(
            snapshot(&json!({ "Snapshot": controls }).to_string()),
            Err(refusing(r"\u{1b}\r\n\u{7f}\u{9b}")),
            "a string value"
        );
        assert_eq!(
            snapshot(&json!({ "Snapshot": ["\u{1b}[31m"] }).to_string()),
            Err(refusing(r#"["\u001b[31m"]"#)),
            "a non-string value is shown as its compact JSON text"
        );
    }

    fn output_globs(json: &serde_json::Value) -> Result<Vec<String>, String> {
        decoded(&json.to_string()).and_then(|payload| payload.output_globs())
    }

    #[test]
    fn output_globs_are_a_list_of_texts_none_when_absent() {
        assert_eq!(output_globs(&json!({})), Ok(vec![]), "absent");
        assert_eq!(output_globs(&json!({ "Outputs": null })), Ok(vec![]), "null");
        assert_eq!(output_globs(&json!({ "Outputs": [] })), Ok(vec![]), "an empty list");
        assert_eq!(
            output_globs(&json!({ "Outputs": ["**/bin/**", "*.dll"] })),
            Ok(vec!["**/bin/**".to_owned(), "*.dll".to_owned()])
        );
        let not_a_list = Err("gate: box payload Outputs is not a list of texts".to_owned());
        assert_eq!(output_globs(&json!({ "Outputs": "**/bin/**" })), not_a_list, "a text");
        assert_eq!(output_globs(&json!({ "Outputs": ["a", 1] })), not_a_list, "a number in the list");
        assert_eq!(
            output_globs(&json!({ "Outputs": ["a", ""] })),
            Err("gate: box payload Outputs holds an empty glob".to_owned())
        );
        assert_eq!(
            output_globs(&json!({ "Outputs": ["bin/[ab].dll"] })),
            Err("gate: box payload Outputs glob 'bin/[ab].dll' holds '[' or ']'".to_owned())
        );
        assert_eq!(
            output_globs(&json!({ "Outputs": ["\u{1b}]"] })),
            Err(r"gate: box payload Outputs glob '\u{1b}]' holds '[' or ']'".to_owned()),
            "a glob shown with its control characters escaped"
        );
    }

    #[test]
    fn failure_output_globs_are_a_list_of_texts_none_when_absent() {
        let failure = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.failure_output_globs());
        assert_eq!(failure(json!({})), Ok(vec![]), "absent");
        assert_eq!(failure(json!({ "FailureOutputs": null })), Ok(vec![]), "null");
        assert_eq!(
            failure(json!({ "FailureOutputs": ["dumps/*.dmp"], "Outputs": ["bin/**"] })),
            Ok(vec!["dumps/*.dmp".to_owned()]),
            "its own key, not Outputs"
        );
        assert_eq!(
            failure(json!({ "FailureOutputs": "dumps/*.dmp" })),
            Err("gate: box payload FailureOutputs is not a list of texts".to_owned())
        );
        assert_eq!(
            failure(json!({ "FailureOutputs": [""] })),
            Err("gate: box payload FailureOutputs holds an empty glob".to_owned())
        );
        assert_eq!(
            failure(json!({ "FailureOutputs": ["d/[x].dmp"] })),
            Err("gate: box payload FailureOutputs glob 'd/[x].dmp' holds '[' or ']'".to_owned())
        );
        assert_eq!(
            output_globs(&json!({ "FailureOutputs": ["d/*.dmp"] })),
            Ok(vec![]),
            "Outputs is not read from it"
        );
    }

    #[test]
    fn spare_folders_are_a_list_of_texts_none_when_absent() {
        let spare = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.spare_folders());
        assert_eq!(spare(json!({})), Ok(vec![]), "absent");
        assert_eq!(spare(json!({ "SpareFolders": null })), Ok(vec![]), "null");
        assert_eq!(
            spare(json!({ "SpareFolders": [".tmp/sweep-logs", "logs"], "FailureOutputs": ["d/*.dmp"] })),
            Ok(vec![".tmp/sweep-logs".to_owned(), "logs".to_owned()]),
            "its own key"
        );
        assert_eq!(
            spare(json!({ "SpareFolders": ".tmp/sweep-logs" })),
            Err("gate: box payload SpareFolders is not a list of texts".to_owned())
        );
        assert_eq!(
            spare(json!({ "SpareFolders": ["logs", 3] })),
            Err("gate: box payload SpareFolders is not a list of texts".to_owned())
        );
        assert_eq!(
            spare(json!({ "SpareFolders": [""] })),
            Err("gate: box payload SpareFolders holds an empty glob".to_owned())
        );
        assert_eq!(
            output_globs(&json!({ "SpareFolders": ["logs"] })),
            Ok(vec![]),
            "Outputs is not read from it"
        );
    }

    #[test]
    fn outputs_full_is_true_or_false_and_false_when_absent() {
        let full = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.outputs_full());
        assert_eq!(full(json!({})), Ok(false), "absent");
        assert_eq!(full(json!({ "OutputsFull": null })), Ok(false), "null");
        assert_eq!(full(json!({ "OutputsFull": true })), Ok(true));
        assert_eq!(full(json!({ "OutputsFull": false })), Ok(false));
        for bad in [json!("true"), json!(1), json!([true])] {
            assert_eq!(
                full(json!({ "OutputsFull": bad })),
                Err("gate: box payload OutputsFull is not true or false".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn outputs_written_is_true_or_false_and_false_when_absent() {
        let written = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.outputs_written());
        assert_eq!(written(json!({})), Ok(false), "absent");
        assert_eq!(written(json!({ "OutputsWritten": null })), Ok(false), "null");
        assert_eq!(written(json!({ "OutputsWritten": true })), Ok(true));
        assert_eq!(written(json!({ "OutputsWritten": false })), Ok(false));
        for bad in [json!("true"), json!(1), json!([true])] {
            assert_eq!(
                written(json!({ "OutputsWritten": bad })),
                Err("gate: box payload OutputsWritten is not true or false".to_owned()),
                "{bad}"
            );
        }
    }

    /// The cross build of the payload `json`, given `Outputs` globs when it names none.
    fn cross_build(json: &serde_json::Value) -> Result<Option<CrossBuild>, String> {
        let mut json = json.clone();
        if json.get("Outputs").is_none() {
            json["Outputs"] = json!(["**/bin/**"]);
        }
        decoded(&json.to_string()).and_then(|payload| payload.cross_build())
    }

    #[test]
    fn a_cross_step_s_start_line_is_told_from_the_lines_that_carry_its_outcome() {
        let start = format!("{CROSS_STEP_START}win-x64: dotnet build -r win-x64");
        let passed = format!("{CROSS_BUILD_START}win-x64 took 12.3 s");
        let failed = format!("{CROSS_BUILD_START}win-x64 failed with exit 3{CROSS_NOT_BROUGHT_BACK}");
        let refused = format!("{CROSS_BUILD_START}win-x64 left a non-Windows file bin/A{CROSS_NOT_BROUGHT_BACK}");

        assert!(is_cross_step_start(&start), "{start}");
        assert!(!is_cross_not_brought_back(&start), "a start is no outcome: {start}");
        for (line, what) in [(&passed, "passed"), (&failed, "failed"), (&refused, "refused")] {
            assert!(!is_cross_step_start(line), "the {what} line is no start: {line}");
        }
        assert!(is_cross_not_brought_back(&failed), "{failed}");
        assert!(is_cross_not_brought_back(&refused), "{refused}");
        assert!(!is_cross_not_brought_back(&passed), "{passed}");
    }

    #[test]
    fn a_cross_build_without_output_globs_is_refused() {
        let asking = |outputs: serde_json::Value| {
            cross_build(&json!({ "Outputs": outputs, "CrossBuild": { "Rid": "win-x64", "Words": ["dotnet", "build"] } }))
        };
        let needs = Err("gate: box payload CrossBuild needs Outputs".to_owned());
        assert_eq!(asking(json!(null)), needs, "null");
        assert_eq!(asking(json!([])), needs, "an empty list");
        assert_eq!(
            decoded(&json!({ "CrossBuild": { "Rid": "win-x64", "Words": ["make"] } }).to_string()).and_then(|payload| payload.cross_build()),
            needs,
            "absent"
        );
        assert_eq!(cross_build(&json!({ "Outputs": [] })), Ok(None), "no cross build needs none");
    }

    #[test]
    fn a_cross_build_is_none_when_absent_and_its_rid_and_words_when_given() {
        assert_eq!(cross_build(&json!({})), Ok(None), "absent");
        assert_eq!(cross_build(&json!({ "CrossBuild": null })), Ok(None), "null");
        assert_eq!(
            cross_build(&json!({ "CrossBuild": { "Rid": "win-x64", "Words": ["dotnet", "build", "-r", "win-x64"] } })),
            Ok(Some(CrossBuild {
                rid: "win-x64".to_owned(),
                words: ["dotnet", "build", "-r", "win-x64"].map(str::to_owned).to_vec(),
            }))
        );
        assert_eq!(
            cross_build(&json!({ "CrossBuild": { "Rid": "osx.13-arm64", "Words": ["make"] } })).map(|cross| cross.map(|cross| cross.rid)),
            Ok(Some("osx.13-arm64".to_owned())),
            "letters, digits, '-' and '.'"
        );
    }

    /// The pre-restore of the payload `json`, or the line refusing it.
    fn pre_restore(json: &serde_json::Value) -> Result<Option<Vec<String>>, String> {
        decoded(&json.to_string()).and_then(|payload| payload.pre_restore())
    }

    #[test]
    fn a_pre_restore_is_none_when_absent_and_its_words_when_given() {
        assert_eq!(pre_restore(&json!({})), Ok(None), "absent");
        assert_eq!(pre_restore(&json!({ "PreRestore": null })), Ok(None), "null");
        assert_eq!(
            pre_restore(&json!({ "PreRestore": ["restore", "p.csproj", "-p:TargetFramework=net8.0"] })),
            Ok(Some(["restore", "p.csproj", "-p:TargetFramework=net8.0"].map(str::to_owned).to_vec()))
        );
    }

    #[test]
    fn a_malformed_pre_restore_is_refused_with_its_usage_line() {
        let usage = Err("gate: box payload PreRestore must be a non-empty list of non-empty texts".to_owned());
        for value in [
            json!("restore p.csproj"),
            json!(1),
            json!(true),
            json!({ "Words": ["restore"] }),
            json!([]),
            json!([""]),
            json!(["restore", ""]),
            json!(["restore", 1]),
            json!(["restore", null]),
        ] {
            assert_eq!(pre_restore(&json!({ "PreRestore": value })), usage, "{value}");
        }
    }

    #[test]
    fn a_malformed_cross_build_is_refused_with_its_usage_line() {
        let refused = |value: serde_json::Value, line: &str| {
            assert_eq!(cross_build(&json!({ "CrossBuild": value })), Err(line.to_owned()), "{value}");
        };
        let words = json!(["dotnet", "build"]);
        for value in [json!("win-x64"), json!(["win-x64"]), json!(1), json!(true)] {
            refused(value, "gate: box payload CrossBuild is not an object");
        }
        refused(json!({ "Words": words }), "gate: box payload CrossBuild lacks Rid");
        refused(json!({ "Rid": null, "Words": words }), "gate: box payload CrossBuild lacks Rid");
        refused(json!({ "Rid": "", "Words": words }), "gate: box payload CrossBuild lacks Rid");
        refused(json!({ "Rid": 64, "Words": words }), "gate: box payload CrossBuild Rid is not a text");
        refused(
            json!({ "Rid": "win x64", "Words": words }),
            "gate: box payload CrossBuild Rid 'win x64' holds a character other than a letter, a digit, '-' or '.'",
        );
        refused(
            json!({ "Rid": "../win", "Words": words }),
            "gate: box payload CrossBuild Rid '../win' holds a character other than a letter, a digit, '-' or '.'",
        );
        refused(
            json!({ "Rid": "win\u{1b}", "Words": words }),
            r"gate: box payload CrossBuild Rid 'win\u{1b}' holds a character other than a letter, a digit, '-' or '.'",
        );
        for rid in [".", "..", ".win-x64"] {
            refused(
                json!({ "Rid": rid, "Words": words }),
                &format!("gate: box payload CrossBuild Rid '{rid}' is not a runtime identifier"),
            );
        }
        refused(json!({ "Rid": "win-x64" }), "gate: box payload CrossBuild lacks Words");
        refused(json!({ "Rid": "win-x64", "Words": null }), "gate: box payload CrossBuild lacks Words");
        refused(json!({ "Rid": "win-x64", "Words": [] }), "gate: box payload CrossBuild lacks Words");
        refused(
            json!({ "Rid": "win-x64", "Words": "dotnet build" }),
            "gate: box payload CrossBuild Words is not a list of texts",
        );
        refused(
            json!({ "Rid": "win-x64", "Words": ["dotnet", 1] }),
            "gate: box payload CrossBuild Words is not a list of texts",
        );
        refused(
            json!({ "Rid": "win-x64", "Words": ["dotnet", ""] }),
            "gate: box payload CrossBuild Words holds an empty word",
        );
    }

    const NONCE: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn desktop_is_true_or_false_and_false_when_absent() {
        let desktop = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.desktop());
        assert_eq!(desktop(json!({})), Ok(false), "absent");
        assert_eq!(desktop(json!({ "Desktop": null })), Ok(false), "null");
        assert_eq!(desktop(json!({ "Desktop": true })), Ok(true));
        assert_eq!(desktop(json!({ "Desktop": false })), Ok(false));
        for bad in [json!("true"), json!(1), json!([true])] {
            assert_eq!(
                desktop(json!({ "Desktop": bad })),
                Err("gate: box payload Desktop is not true or false".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn commit_stage_is_true_or_false_and_false_when_absent() {
        let stage = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.commit_stage());
        assert_eq!(stage(json!({})), Ok(false), "absent");
        assert_eq!(stage(json!({ "CommitStage": null })), Ok(false), "null");
        assert_eq!(stage(json!({ "CommitStage": true })), Ok(true));
        assert_eq!(stage(json!({ "CommitStage": false })), Ok(false));
        for bad in [json!("true"), json!(1), json!([true])] {
            assert_eq!(
                stage(json!({ "CommitStage": bad })),
                Err("gate: box payload CommitStage is not true or false".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_commit_stage_s_head_is_a_commit_sha_and_no_other_run_reads_one() {
        let head =
            |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.commit_stage_head().map(|head| head.map(str::to_owned)));
        let sha = "c".repeat(40);
        assert_eq!(head(json!({ "CommitStage": true, "Head": sha })), Ok(Some(sha.clone())));
        assert_eq!(head(json!({ "Head": sha })), Ok(None), "no commit stage");
        assert_eq!(
            head(json!({ "CommitStage": false, "Head": "not a sha" })),
            Ok(None),
            "not read off a commit stage"
        );
        for lacking in [json!({ "CommitStage": true }), json!({ "CommitStage": true, "Head": null })] {
            assert_eq!(
                head(lacking.clone()),
                Err("gate: box payload CommitStage needs Head".to_owned()),
                "{lacking}"
            );
        }
        for (bad, shown) in [
            (json!("C".repeat(40)), "C".repeat(40)),
            (json!("c".repeat(39)), "c".repeat(39)),
            (json!(1), "1".to_owned()),
        ] {
            assert_eq!(
                head(json!({ "CommitStage": true, "Head": bad })),
                Err(format!("gate: remote run payload's Head '{shown}' is not a 40-hex commit sha")),
                "{bad}"
            );
        }
        assert_eq!(
            head(json!({ "CommitStage": "yes", "Head": sha })),
            Err("gate: box payload CommitStage is not true or false".to_owned())
        );
    }

    #[test]
    fn desktop_hidden_is_true_or_false_false_when_absent_and_needs_desktop_session() {
        let hidden = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.desktop_hidden());
        let session = || json!({ "Desktop": true, "DesktopSession": true });
        let with = |value: serde_json::Value| {
            let mut json = session();
            json["DesktopHidden"] = value;
            json
        };
        assert_eq!(hidden(json!({})), Ok(false), "absent");
        assert_eq!(hidden(session()), Ok(false), "absent on a session run");
        assert_eq!(hidden(with(json!(null))), Ok(false), "null");
        assert_eq!(hidden(with(json!(true))), Ok(true));
        assert_eq!(hidden(with(json!(false))), Ok(false));
        assert_eq!(hidden(json!({ "DesktopHidden": false })), Ok(false), "false needs no DesktopSession");
        for bad in [json!("true"), json!(1), json!([true])] {
            assert_eq!(
                hidden(with(bad.clone())),
                Err("gate: box payload DesktopHidden is not true or false".to_owned()),
                "{bad}"
            );
        }
        for not_session in [
            json!({ "Desktop": true, "DesktopHidden": true }),
            json!({ "Desktop": true, "DesktopSession": false, "DesktopHidden": true }),
            json!({ "Desktop": true, "DesktopSession": null, "DesktopHidden": true }),
            json!({ "DesktopHidden": true }),
        ] {
            assert_eq!(
                hidden(not_session.clone()),
                Err("gate: box payload DesktopHidden needs DesktopSession".to_owned()),
                "{not_session}"
            );
        }
        assert_eq!(
            hidden(json!({ "DesktopSession": true, "DesktopHidden": true })),
            Err("gate: box payload DesktopSession needs Desktop".to_owned()),
            "a session without Desktop is refused as it is today"
        );
    }

    #[test]
    fn desktop_session_is_true_or_false_false_when_absent_and_needs_desktop() {
        let session = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.desktop_session());
        assert_eq!(session(json!({})), Ok(false), "absent");
        assert_eq!(session(json!({ "Desktop": true, "DesktopSession": null })), Ok(false), "null");
        assert_eq!(session(json!({ "Desktop": true, "DesktopSession": true })), Ok(true));
        assert_eq!(session(json!({ "Desktop": true, "DesktopSession": false })), Ok(false));
        assert_eq!(session(json!({ "DesktopSession": false })), Ok(false), "false needs no Desktop");
        for bad in [json!("true"), json!(1), json!([true])] {
            assert_eq!(
                session(json!({ "Desktop": true, "DesktopSession": bad })),
                Err("gate: box payload DesktopSession is not true or false".to_owned()),
                "{bad}"
            );
        }
        for desktop in [json!(null), json!(false), json!("true")] {
            assert_eq!(
                session(json!({ "Desktop": desktop, "DesktopSession": true })),
                Err("gate: box payload DesktopSession needs Desktop".to_owned()),
                "{desktop}"
            );
        }
        assert_eq!(
            session(json!({ "DesktopSession": true })),
            Err("gate: box payload DesktopSession needs Desktop".to_owned()),
            "absent Desktop"
        );
    }

    #[test]
    fn a_run_lock_outside_the_name_rule_is_a_usage_line() {
        let lock = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.run_lock().map(|name| name.map(str::to_owned)));
        assert_eq!(lock(json!({})), Ok(None), "absent");
        assert_eq!(lock(json!({ "RunLock": null })), Ok(None), "null");
        assert_eq!(
            lock(json!({ "RunLock": "mac-signing", "RunLockWait": 30 })),
            Ok(Some("mac-signing".to_owned()))
        );
        let too_long = "a".repeat(64);
        for bad in [
            "",
            "-x",
            "Mac",
            "mac_signing",
            "mac.signing",
            "../x",
            "a/b",
            "mac signing",
            "ä",
            too_long.as_str(),
        ] {
            assert_eq!(
                lock(json!({ "RunLock": bad, "RunLockWait": 30 })),
                Err(format!("gate: box payload RunLock is not a lock name: {bad}")),
                "{bad:?}"
            );
        }
        assert_eq!(
            lock(json!({ "RunLock": "a\nb", "RunLockWait": 30 })),
            Err("gate: box payload RunLock is not a lock name: a\\nb".to_owned()),
            "shown escaped"
        );
        for bad in [json!(1), json!(true), json!(["mac-signing"])] {
            assert_eq!(
                lock(json!({ "RunLock": bad, "RunLockWait": 30 })),
                Err("gate: box payload RunLock is not a text".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn run_lock_without_run_lock_wait_is_a_usage_line() {
        let lock = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.run_lock().map(|name| name.map(str::to_owned)));
        for json in [
            json!({ "RunLock": "mac-signing" }),
            json!({ "RunLock": "mac-signing", "RunLockWait": null }),
        ] {
            assert_eq!(
                lock(json.clone()),
                Err("gate: box payload RunLock comes with RunLockWait".to_owned()),
                "{json}"
            );
        }
        assert_eq!(
            lock(json!({ "RunLock": "mac-signing", "RunLockWait": 0 })),
            Err("gate: box payload RunLockWait is not a whole number of seconds".to_owned()),
            "a bad wait is refused as the wait"
        );
        assert_eq!(lock(json!({ "RunLockWait": 30 })), Ok(None), "a wait no lock asks for is ignored");
    }

    #[test]
    fn run_lock_wait_is_whole_seconds_like_timeout() {
        let wait = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.run_lock_wait());
        assert_eq!(wait(json!({})), Ok(None), "absent");
        assert_eq!(wait(json!({ "RunLockWait": null })), Ok(None), "null");
        assert_eq!(wait(json!({ "RunLockWait": 1 })), Ok(Some(1)), "a second");
        assert_eq!(wait(json!({ "RunLockWait": 2_147_483_647 })), Ok(Some(2_147_483_647)), "the ceiling");
        for bad in [json!(0), json!("30"), json!(1.5), json!([30]), json!(-1), json!(2_147_483_648u64)] {
            assert_eq!(
                wait(json!({ "RunLockWait": bad })),
                Err("gate: box payload RunLockWait is not a whole number of seconds".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn desktop_wait_is_whole_seconds_like_timeout() {
        let wait = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.desktop_wait());
        assert_eq!(wait(json!({})), Ok(None), "absent");
        assert_eq!(wait(json!({ "DesktopWait": null })), Ok(None), "null");
        assert_eq!(wait(json!({ "DesktopWait": 1 })), Ok(Some(1)), "a second");
        assert_eq!(wait(json!({ "DesktopWait": 2_147_483_647 })), Ok(Some(2_147_483_647)), "the ceiling");
        for bad in [json!(0), json!("30"), json!(1.5), json!([30]), json!(-1), json!(2_147_483_648u64)] {
            assert_eq!(
                wait(json!({ "DesktopWait": bad })),
                Err("gate: box payload DesktopWait is not a whole number of seconds".to_owned()),
                "{bad}"
            );
        }
    }

    #[test]
    fn an_outputs_nonce_is_32_lower_case_hex_digits() {
        let nonce = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.nonce().map(str::to_owned));
        assert_eq!(nonce(json!({ "Nonce": NONCE })), Ok(NONCE.to_owned()));
        assert_eq!(nonce(json!({})), Err("gate: box payload lacks Nonce".to_owned()));
        for bad in [
            NONCE.to_uppercase(),
            NONCE[1..].to_owned(),
            format!("{NONCE}0"),
            format!("{NONCE}\n"),
            "n1".to_owned(),
        ] {
            assert_eq!(
                nonce(json!({ "Nonce": bad })),
                Err(format!("gate: box payload Nonce is not 32 lower-case hex digits: {}", escaped(&bad))),
                "{bad:?}"
            );
        }
    }

    const WORK: &str = r"D:\gate-remote\work\app-1a2b3c4d";

    fn output_folder(work: &str, folder: &str) -> Result<String, String> {
        decoded(&json!({ "OutputFolder": folder }).to_string()).and_then(|payload| payload.output_folder(work).map(str::to_owned))
    }

    // Tests drive paths through std::path::absolute, which reads them as drive paths only on Windows.
    #[cfg(windows)]
    #[test]
    fn the_output_folder_is_outputs_beside_the_work_folders_parent() {
        for good in [r"D:\gate-remote\outputs", "d:/GATE-REMOTE/outputs", r"D:\gate-remote\work\..\outputs"] {
            assert_eq!(output_folder(WORK, good), Ok(good.to_owned()), "{good}");
        }
        assert_eq!(
            output_folder(r"C:\work\k", r"C:\outputs"),
            Ok(r"C:\outputs".to_owned()),
            "a root on the drive"
        );
        let refused = Err(r"gate: box payload OutputFolder must be D:\gate-remote\outputs".to_owned());
        for bad in [
            r"D:\gate-remote\work\outputs",
            r"D:\other\outputs",
            r"D:\gate-remote\outputs\x",
            r"D:\gate-remote",
        ] {
            assert_eq!(output_folder(WORK, bad), refused, "{bad}");
        }
        assert_eq!(
            output_folder(WORK, "outputs"),
            Err("gate: box payload OutputFolder is not an absolute path on a drive: \"outputs\"".to_owned())
        );
        assert_eq!(output_folder(WORK, ""), Err("gate: box payload lacks OutputFolder".to_owned()));
        assert_eq!(
            output_folder(r"D:\app-1a2b3c4d", r"D:\outputs"),
            Err(r"gate: box payload Work must be <root>\work\<key> to place OutputFolder: D:\app-1a2b3c4d".to_owned())
        );
    }

    fn archive_name(name: &str) -> Result<String, String> {
        decoded(&json!({ "Key": "app-1a2b3c4d", "Name": name }).to_string()).and_then(|payload| payload.archive_name().map(str::to_owned))
    }

    #[test]
    fn the_work_root_of_a_drive_s_own_root_keeps_its_separator() {
        assert_eq!(work_root(r"D:\work\app-1a2b3c4d", PathForm::Windows), Some(r"D:\".to_owned()));
        assert_eq!(
            work_root(r"D:\\work\app-1a2b3c4d", PathForm::Windows),
            Some(r"D:\".to_owned()),
            "a doubled separator"
        );
        assert_eq!(work_root(r"\\work\app-1a2b3c4d", PathForm::Windows), None, "a root of separators alone");
        assert_eq!(work_root(r"D:\gate-remote\app-1a2b3c4d", PathForm::Windows), None, "no work folder");
    }

    #[test]
    fn the_work_root_has_no_trailing_separator() {
        assert_eq!(
            work_root(r"D:\gate-remote\work\app-1a2b3c4d", PathForm::Windows),
            Some(r"D:\gate-remote".to_owned())
        );
        assert_eq!(
            work_root(r"D:\gate-remote\\work\app-1a2b3c4d", PathForm::Windows),
            Some(r"D:\gate-remote".to_owned()),
            "a doubled separator"
        );
        assert_eq!(
            work_root("D:/gate-remote//work/app-1a2b3c4d", PathForm::Windows),
            Some("D:/gate-remote".to_owned()),
            "forward ones"
        );
    }

    #[test]
    fn grandparent_needs_a_work_folder() {
        let outputs = r"D:\gate-remote\outputs";
        assert_eq!(
            output_folder(r"D:\gate-remote\WORK\app-1a2b3c4d", outputs),
            Ok(outputs.to_owned()),
            "work in any case"
        );
        for work in [
            r"D:\gate-remote\other\app-1a2b3c4d",
            r"D:\gate-remote\works\app-1a2b3c4d",
            r"D:\gate-remote\work.\app-1a2b3c4d",
        ] {
            assert_eq!(
                output_folder(work, outputs),
                Err(format!(r"gate: box payload Work must be <root>\work\<key> to place OutputFolder: {work}")),
                "{work}"
            );
        }
    }

    #[test]
    fn a_path_with_a_part_ending_in_a_dot_or_space_is_not_the_one_expected() {
        let refused = Err(r"gate: box payload OutputFolder must be D:\gate-remote\outputs".to_owned());
        for bad in [
            r"D:\gate-remote\outputs.",
            r"D:\gate-remote\outputs ",
            r"D:\gate-remote.\outputs",
            r"D:\gate-remote \outputs",
            "D:/gate-remote/outputs..",
        ] {
            assert_eq!(output_folder(WORK, bad), refused, "{bad:?}");
        }
    }

    #[test]
    fn an_archive_name_needs_a_work_folder_key() {
        let name = format!("app-1a2b3c4d-{NONCE}.tar.zst");
        let named = |json: serde_json::Value| decoded(&json.to_string()).and_then(|payload| payload.archive_name().map(str::to_owned));
        assert_eq!(named(json!({ "Name": name })), Err("gate: box payload lacks Key".to_owned()));
        assert_eq!(
            named(json!({ "Key": "app 1", "Name": name })),
            Err("gate: box payload Key is not a work-folder key: app 1".to_owned())
        );
    }

    #[test]
    fn an_archive_name_is_the_work_folders_key_and_an_outputs_nonce() {
        let good = format!("app-1a2b3c4d-{NONCE}.tar.zst");
        assert_eq!(archive_name(&good), Ok(good.clone()));
        for bad in [
            format!("app-1a2b3c4d-{NONCE}.tar.xz"),
            format!("other-{NONCE}.tar.zst"),
            format!("APP-1A2B3C4D-{NONCE}.tar.zst"),
            format!("app-1a2b3c4d-{}.tar.zst", NONCE.to_uppercase()),
            format!("app-1a2b3c4d-{}.tar.zst", &NONCE[1..]),
            format!(r"..\app-1a2b3c4d-{NONCE}.tar.zst"),
            format!("app-1a2b3c4d-{NONCE}.tar.zst\n"),
            format!("app-1a2b3c4d{NONCE}.tar.zst"),
        ] {
            assert_eq!(
                archive_name(&bad),
                Err(format!(
                    "gate: remote outputs archive name '{}' is not an outputs archive of this work folder",
                    escaped(&bad)
                )),
                "{bad:?}"
            );
        }
        assert_eq!(archive_name(""), Err("gate: box payload lacks Name".to_owned()));
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A run payload of the work folder `app-1a2b3c4d` under `D:\gate-remote`, its bare repository `app.git`, with
    /// `pair` as its `Pair`.
    fn with_pair(pair: serde_json::Value) -> serde_json::Value {
        let mut payload = json!({
            "Key": "app-1a2b3c4d",
            "Work": WORK,
            "Bare": r"D:\gate-remote\app.git",
        });
        payload["Pair"] = pair;
        payload
    }

    /// A pair's leaf, and each sibling's name and bare repository.
    type LaidOut = (String, Vec<(String, String)>);

    /// The leaf and each sibling's name and bare repository the payload `json` lays out, `None` for no pair; else the
    /// line refusing it.
    fn laid_out(json: &serde_json::Value) -> Result<Option<LaidOut>, String> {
        let pair = decoded(&json.to_string())?.pair()?;
        Ok(pair.map(|pair| {
            let siblings = pair
                .siblings()
                .iter()
                .map(|sibling| (sibling.name().to_owned(), sibling.bare().to_owned()))
                .collect();
            (pair.leaf().to_owned(), siblings)
        }))
    }

    /// The refusal line of the payload `json`'s pair.
    fn refused_pair(json: &serde_json::Value) -> String {
        laid_out(json).err().unwrap_or_else(|| format!("not refused: {json}"))
    }

    #[test]
    fn a_pair_absent_or_null_is_a_run_of_one_repo() {
        let mut payload = with_pair(json!(null));
        assert_eq!(laid_out(&payload), Ok(None), "null");
        if let Some(object) = payload.as_object_mut() {
            object.remove("Pair");
        }
        assert_eq!(laid_out(&payload), Ok(None), "absent");
    }

    #[test]
    fn a_pair_puts_each_siblings_bare_repository_beside_the_main_ones() {
        let payload = with_pair(json!({"Leaf": "app", "Siblings": ["yaat-server", "a.b", "Lib_2"]}));
        let siblings = [
            ("yaat-server", r"D:\gate-remote\yaat-server.git"),
            ("a.b", r"D:\gate-remote\a-b.git"),
            ("Lib_2", r"D:\gate-remote\Lib_2.git"),
        ]
        .map(|(name, bare)| (name.to_owned(), bare.to_owned()));
        assert_eq!(laid_out(&payload), Ok(Some(("app".to_owned(), siblings.to_vec()))));
    }

    #[test]
    fn a_pair_that_is_not_an_object_of_a_leaf_and_a_list_of_siblings_is_refused() {
        let refused = "gate: box payload Pair is not an object of a Leaf text and a Siblings list of texts";
        for bad in [
            json!("app"),
            json!(["app"]),
            json!({"Siblings": ["lib"]}),
            json!({"Leaf": 1, "Siblings": ["lib"]}),
            json!({"Leaf": "app"}),
            json!({"Leaf": "app", "Siblings": "lib"}),
            json!({"Leaf": "app", "Siblings": ["lib", 1]}),
        ] {
            assert_eq!(refused_pair(&with_pair(bad.clone())), refused, "{bad}");
        }
    }

    #[test]
    fn a_pair_refuses_a_name_the_box_cannot_lay_out() {
        for bad in ["..", r"a\b", "nul.txt", ".x", "x.", ""] {
            let line = format!(
                "gate: box payload Pair name '{}' is not a folder name of letters, digits, '.', '_' and '-' not starting or \
                 ending with a dot, not a device name",
                escaped(bad)
            );
            assert_eq!(
                refused_pair(&with_pair(json!({"Leaf": "app", "Siblings": ["lib", bad]}))),
                line,
                "sibling {bad:?}"
            );
            assert_eq!(refused_pair(&with_pair(json!({"Leaf": bad, "Siblings": ["lib"]}))), line, "leaf {bad:?}");
        }
    }

    #[test]
    fn a_pair_names_one_to_eight_siblings() {
        let names = |count: usize| (1..=count).map(|number| format!("s{number}")).collect::<Vec<_>>();
        assert_eq!(
            refused_pair(&with_pair(json!({"Leaf": "app", "Siblings": []}))),
            "gate: box payload Pair names no sibling"
        );
        assert!(
            laid_out(&with_pair(json!({"Leaf": "app", "Siblings": names(8)}))).is_ok_and(|pair| pair.is_some()),
            "eight"
        );
        assert_eq!(
            refused_pair(&with_pair(json!({"Leaf": "app", "Siblings": names(9)}))),
            "gate: box payload Pair names more than 8 siblings"
        );
    }

    #[test]
    fn a_pair_refuses_names_equal_ignoring_case() {
        assert_eq!(
            refused_pair(&with_pair(json!({"Leaf": "main", "Siblings": ["App", "app"]}))),
            "gate: box payload Pair names app and App, equal ignoring case"
        );
        assert_eq!(
            refused_pair(&with_pair(json!({"Leaf": "app", "Siblings": ["lib", "APP"]}))),
            "gate: box payload Pair names APP and app, equal ignoring case",
            "a sibling named as the leaf"
        );
    }

    #[test]
    fn a_pair_refuses_siblings_sharing_a_bare_repository() {
        assert_eq!(
            refused_pair(&with_pair(json!({"Leaf": "app", "Siblings": ["a.b", "a-b"]}))),
            "gate: box payload Pair sibling a-b would share the bare repository a-b.git"
        );
        let mut worktree = with_pair(json!({"Leaf": "app-wt", "Siblings": ["App"]}));
        worktree["Key"] = json!("app-wt-1a2b3c4d");
        worktree["Work"] = json!(r"D:\gate-remote\work\app-wt-1a2b3c4d");
        assert_eq!(
            refused_pair(&worktree),
            "gate: box payload Pair sibling App would share the bare repository App.git",
            "a sibling named as the main checkout, whose bare is app.git"
        );
    }

    #[test]
    fn a_pair_needs_the_key_of_its_leaf() {
        assert!(laid_out(&with_pair(json!({"Leaf": "app", "Siblings": ["lib"]}))).is_ok_and(|pair| pair.is_some()));
        let refusing = |key: &str, leaf: &str| format!("gate: box payload Key {key} is not the work-folder key of the Pair's Leaf {leaf}");
        assert_eq!(
            refused_pair(&with_pair(json!({"Leaf": "other", "Siblings": ["lib"]}))),
            refusing("app-1a2b3c4d", "other")
        );
        assert_eq!(
            refused_pair(&with_pair(json!({"Leaf": "App", "Siblings": ["lib"]}))),
            refusing("app-1a2b3c4d", "App"),
            "the key keeps the leaf's case"
        );
        for key in ["app-1A2B3C4D", "app-1a2b3c4", "app-1a2b3c4d0", "app1a2b3c4d"] {
            let mut payload = with_pair(json!({"Leaf": "app", "Siblings": ["lib"]}));
            payload["Key"] = json!(key);
            payload["Work"] = json!(format!(r"D:\gate-remote\work\{key}"));
            assert_eq!(refused_pair(&payload), refusing(key, "app"), "{key}");
        }
    }

    // Tests drive paths through std::path::absolute, which reads them as drive paths only on Windows.
    #[cfg(windows)]
    #[test]
    fn a_pair_needs_a_bare_repository_beside_the_work_folders() {
        assert!(
            laid_out(&json!({"Key": "app-1a2b3c4d", "Work": WORK, "Bare": "d:/GATE-REMOTE/App.GIT", "Pair": {"Leaf": "app", "Siblings": ["lib"]}}))
                .is_ok_and(|pair| pair.is_some()),
            "compared without regard to case"
        );
        for bad in [
            r"D:\other\app.git",
            r"D:\gate-remote\app",
            r"D:\gate-remote\a b.git",
            r"D:\gate-remote\work\app.git",
            r"D:\gate-remote\.git",
            r"D:\gate-remote\a.b.git",
        ] {
            let mut payload = with_pair(json!({"Leaf": "app", "Siblings": ["lib"]}));
            payload["Bare"] = json!(bad);
            assert_eq!(
                refused_pair(&payload),
                format!(r"gate: box payload Bare must be D:\gate-remote\<name>.git with a Pair: {bad}"),
                "{bad}"
            );
        }
        let mut outside = with_pair(json!({"Leaf": "app", "Siblings": ["lib"]}));
        outside["Work"] = json!(r"D:\gate-remote\app-1a2b3c4d");
        assert_eq!(
            refused_pair(&outside),
            r"gate: box payload Work must be <root>\work\<key> with a Pair: D:\gate-remote\app-1a2b3c4d"
        );
    }

    /// The sibling commits of `snapshots` for a pair of `lib` and `tools`; else the line refusing them.
    fn sibling_snapshots(snapshots: &serde_json::Value) -> Result<Vec<String>, String> {
        let mut json = with_pair(json!({"Leaf": "app", "Siblings": ["lib", "tools"]}));
        json["SiblingSnapshots"] = snapshots.clone();
        let payload = decoded(&json.to_string())?;
        let pair = payload.pair()?.ok_or("a pair is given")?;
        payload
            .sibling_snapshots(&pair)
            .map(|commits| commits.into_iter().map(str::to_owned).collect())
    }

    #[test]
    fn sibling_snapshots_name_exactly_the_pairs_siblings() {
        let other = "fedcba9876543210fedcba9876543210fedcba98";
        assert_eq!(
            sibling_snapshots(&json!({"tools": other, "lib": SHA})),
            Ok(vec![SHA.to_owned(), other.to_owned()]),
            "in the pair's order"
        );
        let refused = Err("gate: box payload SiblingSnapshots must name exactly the Pair's siblings: lib, tools".to_owned());
        for bad in [
            json!(null),
            json!({}),
            json!({"lib": SHA}),
            json!({"lib": SHA, "tools": SHA, "app": SHA}),
            json!({"lib": SHA, "Tools": SHA}),
            json!({"lib": SHA, "other": SHA}),
        ] {
            assert_eq!(sibling_snapshots(&bad), refused, "{bad}");
        }
        assert_eq!(
            sibling_snapshots(&json!([SHA, SHA])),
            Err("gate: box payload SiblingSnapshots is not an object".to_owned())
        );
    }

    #[test]
    fn a_sibling_snapshot_is_exactly_40_lowercase_hex_digits() {
        let refusing = |value: &str| {
            Err(format!(
                "gate: remote run payload's SiblingSnapshots tools '{value}' is not a 40-hex commit sha"
            ))
        };
        let upper = SHA.to_uppercase();
        assert_eq!(sibling_snapshots(&json!({"lib": SHA, "tools": &upper})), refusing(&upper));
        assert_eq!(sibling_snapshots(&json!({"lib": SHA, "tools": &SHA[1..]})), refusing(&SHA[1..]));
        assert_eq!(sibling_snapshots(&json!({"lib": SHA, "tools": null})), refusing(""));
        assert_eq!(sibling_snapshots(&json!({"lib": SHA, "tools": 3})), refusing("3"));
        assert_eq!(sibling_snapshots(&json!({"lib": SHA, "tools": "\u{1b}"})), refusing(r"\u{1b}"));
    }

    /// The main repo's default branch the payload with `base` as its `Base` names; else the line refusing it.
    fn base(base: &serde_json::Value) -> Result<Option<String>, String> {
        let mut json = with_pair(json!({"Leaf": "app", "Siblings": ["lib", "tools"]}));
        json["Base"] = base.clone();
        let payload = decoded(&json.to_string())?;
        payload.base().map(|name| name.map(str::to_owned))
    }

    /// The default branch of each sibling of a pair of `lib` and `tools` that `bases` names; else the line refusing
    /// them.
    fn sibling_bases(bases: &serde_json::Value) -> Result<Vec<Option<String>>, String> {
        let mut json = with_pair(json!({"Leaf": "app", "Siblings": ["lib", "tools"]}));
        json["SiblingBases"] = bases.clone();
        let payload = decoded(&json.to_string())?;
        let pair = payload.pair()?.ok_or("a pair is given")?;
        payload
            .sibling_bases(&pair)
            .map(|names| names.into_iter().map(|name| name.map(str::to_owned)).collect())
    }

    #[test]
    fn a_branch_name_is_accepted() {
        for name in ["main", "release/1.2", "feat-x_y"] {
            assert_eq!(base(&json!(name)), Ok(Some(name.to_owned())), "{name}");
            assert_eq!(sibling_bases(&json!({ "tools": name })), Ok(vec![None, Some(name.to_owned())]), "{name}");
        }
        assert_eq!(base(&json!(null)), Ok(None), "null is none");
        let absent = decoded(&with_pair(json!({"Leaf": "app", "Siblings": ["lib"]})).to_string());
        assert_eq!(absent.map(|payload| payload.base() == Ok(None)), Ok(true), "no Base is none");
        assert_eq!(sibling_bases(&json!(null)), Ok(vec![None, None]), "null is none for each");
        assert_eq!(sibling_bases(&json!({"lib": null})), Ok(vec![None, None]), "a null name is none");
    }

    #[test]
    fn a_name_that_is_not_a_plain_branch_is_refused() {
        let long = "a".repeat(201);
        let bad = [
            json!("-x"),
            json!(".x"),
            json!("/x"),
            json!("x/"),
            json!("x."),
            json!("x.lock"),
            json!("x.LOCK"),
            json!("release/.next"),
            json!("a.lock/b"),
            json!("a/.b"),
            json!("a/B.LOCK/c"),
            json!("a..b"),
            json!("a//b"),
            json!("a b"),
            json!("a:b"),
            json!("a~1"),
            json!("a^"),
            json!(""),
            json!(long),
            json!(3),
        ];
        for value in bad {
            let shown = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            assert_eq!(
                base(&value),
                Err(format!("gate: box payload Base is not a branch name: {shown}")),
                "{value}"
            );
            assert_eq!(
                sibling_bases(&json!({ "tools": value })),
                Err(format!("gate: box payload SiblingBases tools is not a branch name: {shown}")),
                "{value}"
            );
        }
        assert_eq!(
            base(&json!("a\u{1b}")),
            Err(r"gate: box payload Base is not a branch name: a\u{1b}".to_owned())
        );
        assert_eq!(base(&json!("a".repeat(200))), Ok(Some("a".repeat(200))), "200 bytes is the most");
        assert_eq!(
            sibling_bases(&json!(["main"])),
            Err("gate: box payload SiblingBases is not an object".to_owned())
        );
    }

    #[test]
    fn sibling_bases_naming_a_non_sibling_is_refused() {
        assert_eq!(
            sibling_bases(&json!({"lib": "main", "app": "main"})),
            Err("gate: box payload SiblingBases names app, which is not a sibling of the Pair".to_owned())
        );
        assert_eq!(
            sibling_bases(&json!({"Lib": "main"})),
            Err("gate: box payload SiblingBases names Lib, which is not a sibling of the Pair".to_owned()),
            "a sibling's name exactly"
        );
    }

    /// The LFS digest of each sibling of a pair of `lib` and `tools` that `digests` names, or of no pair when `paired`
    /// is false; else the line refusing them.
    fn sibling_lfs_digests(digests: &serde_json::Value, paired: bool) -> Result<Vec<Option<String>>, String> {
        let mut json = if paired {
            with_pair(json!({"Leaf": "app", "Siblings": ["lib", "tools"]}))
        } else {
            json!({})
        };
        json["SiblingLfsDigests"] = digests.clone();
        let payload = decoded(&json.to_string())?;
        let pair = payload.pair()?;
        payload
            .sibling_lfs_digests(pair.as_ref())
            .map(|digests| digests.into_iter().map(|digest| digest.map(str::to_owned)).collect())
    }

    /// `SiblingLfsDigests` names only siblings of the pair, each value 64 lower-case hex digits as `LfsDigest` is; a
    /// sibling it does not name, a null value, or no `SiblingLfsDigests` at all is none; with no `Pair` it is refused.
    #[test]
    fn sibling_lfs_digests_are_64_lower_case_hex_digits_of_siblings() {
        let good = "0a".repeat(32);
        assert_eq!(
            sibling_lfs_digests(&json!({ "tools": good, "lib": good }), true),
            Ok(vec![Some(good.clone()), Some(good.clone())]),
            "one per sibling, in the pair's order"
        );
        assert_eq!(sibling_lfs_digests(&json!({ "tools": good }), true), Ok(vec![None, Some(good.clone())]));
        assert_eq!(sibling_lfs_digests(&json!(null), true), Ok(vec![None, None]), "null is none for each");
        let absent = decoded(&with_pair(json!({"Leaf": "app", "Siblings": ["lib"]})).to_string()).and_then(|payload| {
            let pair = payload.pair()?;
            payload
                .sibling_lfs_digests(pair.as_ref())
                .map(|digests| digests.into_iter().map(|digest| digest.map(str::to_owned)).collect::<Vec<_>>())
        });
        assert_eq!(absent, Ok(vec![None]), "no SiblingLfsDigests is none for each");
        assert_eq!(sibling_lfs_digests(&json!(null), false), Ok(Vec::new()), "no pair and none sent");
        for bad in [json!(good.to_uppercase()), json!(&good[..63]), json!(format!("{good}0")), json!(12)] {
            let shown = bad.as_str().map_or_else(|| bad.to_string(), str::to_owned);
            assert_eq!(
                sibling_lfs_digests(&json!({ "lib": bad }), true),
                Err(format!(
                    "gate: box payload SiblingLfsDigests lib is not 64 lower-case hex digits: {shown}"
                )),
                "{shown}"
            );
        }
        assert_eq!(
            sibling_lfs_digests(&json!({ "app": good }), true),
            Err("gate: box payload SiblingLfsDigests names app, which is not a sibling of the Pair".to_owned())
        );
        assert_eq!(
            sibling_lfs_digests(&json!({ "lib": good }), false),
            Err("gate: box payload SiblingLfsDigests needs a Pair".to_owned())
        );
        assert_eq!(
            sibling_lfs_digests(&json!([good]), true),
            Err("gate: box payload SiblingLfsDigests is not an object".to_owned())
        );
    }

    /// The bare repository of the sibling a payload of a pair of `lib` and `tools`, or of no pair when `paired` is
    /// false, names as `LfsRepo` (`None` for no key); else the line refusing it.
    fn lfs_repo(repo: Option<&str>, paired: bool) -> Result<Option<String>, String> {
        let mut json = if paired {
            with_pair(json!({"Leaf": "app", "Siblings": ["lib", "tools"]}))
        } else {
            json!({})
        };
        if let Some(repo) = repo {
            json["LfsRepo"] = json!(repo);
        }
        let payload = decoded(&json.to_string())?;
        let pair = payload.pair()?;
        payload.lfs_repo(pair.as_ref())
    }

    /// `LfsRepo` names a sibling of the pair exactly, and gives that sibling's bare repository; none is the main
    /// repo's store, and with no `Pair` it is refused.
    #[test]
    fn lfs_repo_names_a_sibling_of_the_pair_exactly() {
        assert_eq!(lfs_repo(None, true), Ok(None), "no LfsRepo is the main repo's store");
        assert_eq!(lfs_repo(None, false), Ok(None), "nor with no pair");
        assert_eq!(lfs_repo(Some("lib"), false), Err("gate: box payload LfsRepo needs a Pair".to_owned()));
        assert_eq!(
            lfs_repo(Some("app"), true),
            Err("gate: box payload LfsRepo app is not a sibling of the pair".to_owned())
        );
        assert_eq!(
            lfs_repo(Some("Lib"), true),
            Err("gate: box payload LfsRepo Lib is not a sibling of the pair".to_owned()),
            "a sibling's name exactly"
        );
        assert_eq!(lfs_repo(Some("tools"), true), Ok(Some(r"D:\gate-remote\tools.git".to_owned())));
    }

    #[test]
    fn the_trees_of_a_run_without_a_pair_are_its_work_folder() {
        assert_eq!(
            super::trees(r"D:\gate-remote\work\app-1a2b3c4d", None, PathForm::Windows),
            (r"D:\gate-remote\work\app-1a2b3c4d".to_owned(), Vec::<String>::new())
        );
    }

    #[test]
    fn the_trees_of_a_pair_put_the_main_and_each_sibling_in_the_work_folder() {
        assert_eq!(
            super::trees(r"D:\gate-remote\work\app-1a2b3c4d", Some(("app", &["tools", "lib"])), PathForm::Windows),
            (
                r"D:\gate-remote\work\app-1a2b3c4d\app".to_owned(),
                vec![
                    r"D:\gate-remote\work\app-1a2b3c4d\tools".to_owned(),
                    r"D:\gate-remote\work\app-1a2b3c4d\lib".to_owned(),
                ]
            )
        );
    }

    /// The payload `json` read under the Unix form.
    fn decoded_unix(json: &serde_json::Value) -> Result<Payload, String> {
        Payload::decode(&STANDARD.encode(json.to_string()), PathForm::Unix)
    }

    /// A work folder on a Unix box.
    const UNIX_WORK: &str = "/Users/b/gate-remote/work/repo-0123abcd";

    fn unix_path(value: &str) -> Result<String, String> {
        decoded_unix(&json!({ "Work": value })).and_then(|payload| payload.path("Work").map(str::to_owned))
    }

    #[test]
    fn a_unix_path_is_absolute_with_no_backslash_control_character_or_dot_name() {
        for good in [UNIX_WORK, "/w", "/Users/b/a b/k.git"] {
            assert_eq!(unix_path(good), Ok(good.to_owned()), "{good}");
        }
        assert_eq!(
            unix_path("/Users/b/"),
            Ok("/Users/b/".to_owned()),
            "a trailing separator is the work folder's to refuse"
        );
        for bad in [
            "w",
            "Users/b/w",
            "./w",
            "-bare",
            r"C:\w",
            "c:/w",
            r"/Users/b\w",
            "/Users/../w",
            "/Users/b/..",
            "/Users/./w",
            "/Users//b",
            "//Users/b",
            "/Users/b//",
            "/",
            "//",
            "/Users/b\nx",
            "/Users/b\u{1}",
            "/Users/b\u{1f}",
        ] {
            assert_eq!(
                unix_path(bad),
                Err(format!("gate: box payload Work is not an absolute path: {bad:?}")),
                "{bad:?}"
            );
        }
        assert_eq!(unix_path(""), Err("gate: box payload lacks Work".to_owned()), "an empty path is lacking");
    }

    #[test]
    fn the_windows_form_refuses_a_slash_rooted_path() {
        for rooted in [UNIX_WORK, "/w"] {
            assert_eq!(
                path(rooted),
                Err(format!("gate: box payload Work is not an absolute path on a drive: {rooted:?}")),
                "{rooted}"
            );
        }
    }

    /// The key and work folder of a Unix payload of `key` and `work`; else the line refusing them.
    fn unix_work_folder(key: &str, work: &str) -> Result<(String, String), String> {
        decoded_unix(&json!({ "Key": key, "Work": work }))
            .and_then(|payload| payload.work_folder().map(|(key, work)| (key.to_owned(), work.to_owned())))
    }

    #[test]
    fn a_unix_work_folder_ends_in_its_key_exactly() {
        assert_eq!(
            unix_work_folder("repo-0123abcd", UNIX_WORK),
            Ok(("repo-0123abcd".to_owned(), UNIX_WORK.to_owned()))
        );
        let trailing = format!("{UNIX_WORK}/");
        assert_eq!(
            unix_work_folder("repo-0123abcd", &trailing),
            Err(format!("gate: box payload Work must not end with a separator: {trailing}"))
        );
        for key in ["REPO-0123ABCD", "Repo-0123abcd"] {
            assert_eq!(
                unix_work_folder(key, UNIX_WORK),
                Err(format!("gate: box payload Key is not a work-folder key: {key}")),
                "{key}"
            );
        }
        assert_eq!(
            unix_work_folder("repo-0123abcd", "/Users/b/gate-remote/work/REPO-0123ABCD"),
            Err("gate: box payload Key is not a work-folder key: repo-0123abcd".to_owned())
        );
    }

    #[test]
    fn a_unix_lock_is_the_work_folder_and_lock_byte_for_byte() {
        let lock = |value: &str| {
            decoded_unix(&json!({ "Lock": value })).and_then(|payload| payload.beside_work("Lock", UNIX_WORK, "lock").map(str::to_owned))
        };
        let good = format!("{UNIX_WORK}.lock");
        assert_eq!(lock(&good), Ok(good.clone()));
        let refused = Err(format!("gate: box payload Lock must be {UNIX_WORK}.lock"));
        for bad in [
            "/Users/b/gate-remote/work/REPO-0123abcd.lock",
            "/users/b/gate-remote/work/repo-0123abcd.lock",
            "/Users/b/gate-remote/work/repo-0123abcd.LOCK",
            "/Users/b/gate-remote/work/other.lock",
            "/Users/b/gate-remote/work/repo-0123abcd.index",
        ] {
            assert_eq!(lock(bad), refused, "{bad}");
        }
        let dotted = "/Users/b/gate-remote/work/../work/repo-0123abcd.lock";
        assert_eq!(
            lock(dotted),
            Err(format!("gate: box payload Lock is not an absolute path: {dotted:?}")),
            "a '..' name never reaches the compare"
        );
    }

    #[test]
    fn a_unix_output_folder_is_outputs_beside_the_work_folders_parent() {
        let folder = |work: &str, value: &str| {
            decoded_unix(&json!({ "OutputFolder": value })).and_then(|payload| payload.output_folder(work).map(str::to_owned))
        };
        assert_eq!(
            folder(UNIX_WORK, "/Users/b/gate-remote/outputs"),
            Ok("/Users/b/gate-remote/outputs".to_owned())
        );
        let refused = Err("gate: box payload OutputFolder must be /Users/b/gate-remote/outputs".to_owned());
        for bad in [
            "/Users/b/gate-remote/OUTPUTS",
            "/Users/b/gate-remote/outputs/",
            "/Users/b/gate-remote/work/outputs",
            "/Users/b/other/outputs",
        ] {
            assert_eq!(folder(UNIX_WORK, bad), refused, "{bad}");
        }
        assert_eq!(
            folder("/Users/b/repo-0123abcd", "/Users/outputs"),
            Err("gate: box payload Work must be <root>/work/<key> to place OutputFolder: /Users/b/repo-0123abcd".to_owned())
        );
    }

    #[test]
    fn a_unix_work_root_is_the_folder_above_work_and_none_for_the_root() {
        assert_eq!(work_root("/x/work/k", PathForm::Unix), Some("/x".to_owned()));
        assert_eq!(work_root(UNIX_WORK, PathForm::Unix), Some("/Users/b/gate-remote".to_owned()));
        assert_eq!(work_root("/work/k", PathForm::Unix), None, "no root above /work");
        assert_eq!(work_root("/x/other/k", PathForm::Unix), None, "no work folder");
        assert_eq!(
            work_root("/x:/work/k", PathForm::Unix),
            Some("/x:".to_owned()),
            "a name ending in ':' is no drive"
        );
    }

    #[test]
    fn a_unix_job_name_has_no_local_prefix() {
        let key = "repo-0123abcd";
        let job = |value: &str| decoded_unix(&json!({ "Job": value })).and_then(|payload| payload.job(key).map(str::to_owned));
        let good = format!("gate-remote-{key}-0123456789ab");
        assert_eq!(job(&good), Ok(good.clone()));
        let windows = format!(r"Local\gate-remote-{key}-0123456789ab");
        assert_eq!(
            job(&windows),
            Err(format!("gate: box payload Job is not this work folder's job name: {windows}"))
        );
        assert!(!super::is_job_name(&windows, key, PathForm::Unix));
        assert!(super::is_job_name(&windows, key, PathForm::Windows), "the Windows form keeps its prefix");
        assert!(
            super::is_recorded_job_name("gate-remote-REPO-0123ABCD-0123456789ab", key, PathForm::Unix),
            "a record written under another case of the key"
        );
        assert!(!super::is_recorded_job_name(&windows, key, PathForm::Unix));
    }

    #[test]
    fn the_trees_of_a_unix_pair_are_joined_with_a_slash() {
        assert_eq!(
            super::trees(UNIX_WORK, Some(("app", &["tools", "lib"])), PathForm::Unix),
            (format!("{UNIX_WORK}/app"), vec![format!("{UNIX_WORK}/tools"), format!("{UNIX_WORK}/lib")])
        );
        assert_eq!(
            super::trees(UNIX_WORK, None, PathForm::Unix),
            (UNIX_WORK.to_owned(), Vec::<String>::new())
        );
    }

    /// Each sibling's bare repository a Unix pair payload with the bare repository `bare` and the work folder `work`
    /// lays out; else the line refusing it.
    fn unix_pair_bares(bare: &str, work: &str) -> Result<Option<Vec<String>>, String> {
        let payload = decoded_unix(&json!({
            "Key": "app-1a2b3c4d",
            "Work": work,
            "Bare": bare,
            "Pair": {"Leaf": "app", "Siblings": ["lib"]},
        }))?;
        let pair = payload.pair()?;
        Ok(pair.map(|pair| pair.siblings().iter().map(|sibling| sibling.bare().to_owned()).collect()))
    }

    #[test]
    fn a_unix_pair_puts_each_bare_repository_beside_the_main_one_byte_for_byte() {
        let work = "/g/work/app-1a2b3c4d";
        assert_eq!(unix_pair_bares("/g/app.git", work), Ok(Some(vec!["/g/lib.git".to_owned()])));
        for bad in ["/G/app.git", "/g/work/app.git", "/other/app.git", "/g/app"] {
            assert_eq!(
                unix_pair_bares(bad, work),
                Err(format!("gate: box payload Bare must be /g/<name>.git with a Pair: {bad}")),
                "{bad}"
            );
        }
        assert_eq!(
            unix_pair_bares("/g/app.git", "/g/app-1a2b3c4d"),
            Err("gate: box payload Work must be <root>/work/<key> with a Pair: /g/app-1a2b3c4d".to_owned())
        );
        assert_eq!(super::bare_stem("/g/app.git", "/g", PathForm::Unix), Some("app"));
        assert_eq!(
            super::bare_stem("/g/app.git", "/G", PathForm::Unix),
            None,
            "the folder is compared byte for byte"
        );
    }

    #[test]
    fn root_lines_are_the_prefix_the_escaped_why_and_the_step() {
        assert_eq!(
            root_unsafe_line("D:\\g lets S-1-5-11 add\u{1b}", "install-x -Only \"Gate work root\""),
            concat!(
                r#"gate: the builder's work root is not locked down: D:\g lets S-1-5-11 add\u{1b}; "#,
                r#"run the installer's "Gate work root" step (install-x -Only "Gate work root")"#
            )
        );
        assert_eq!(
            root_busy_line("D:\\g is open\u{1b}"),
            r"gate: the builder's work root is busy: D:\g is open\u{1b}"
        );
    }

    #[test]
    fn the_sdk_list_is_the_first_word_of_each_line_joined() {
        assert_eq!(
            sdk_list("8.0.415 [/usr/local/share/dotnet/sdk]\n10.0.100 [/usr/local/share/dotnet/sdk]\n"),
            "8.0.415,10.0.100"
        );
        assert_eq!(sdk_list(""), "none");
        assert_eq!(sdk_list("\n  \n"), "none", "blank lines name nothing");
        let crlf = "8.0.404 [C:\\Program Files\\dotnet\\sdk]\r\n\r\n  9.0.100 [C:\\Program Files\\dotnet\\sdk]\r\n";
        assert_eq!(sdk_list(crlf), "8.0.404,9.0.100");
        assert_eq!(sdk_list("\r\n  \n"), "none");
    }

    #[test]
    fn the_version_line_names_the_build_version() {
        assert_eq!(version_line(), format!("gate: remote version {}", super::build_version()));
    }

    #[test]
    fn the_created_and_sdks_lines_escape_outside_text() {
        assert_eq!(created_line("/r/a\nb.git"), r"gate: remote created /r/a\nb.git");
        assert_eq!(sdks_line("8.0.415,9\u{1b}"), r"gate: remote sdks 8.0.415,9\u{1b}");
        assert_eq!(created_line(r"D:\gate-remote\app.git"), r"gate: remote created D:\gate-remote\app.git");
        let bidi = "D:\\gate-remote\\a\u{202e}b.git";
        assert_eq!(created_line(bidi), format!("gate: remote created {}", escaped(bidi)));
        assert!(!created_line(bidi).contains('\u{202e}'), "the mark is escaped: {}", created_line(bidi));
    }

    #[test]
    fn the_back_commits_line_names_each_repo_and_its_commit() {
        let (main, lib) = ("a".repeat(40), "b".repeat(40));
        assert_eq!(
            back_commits_line(&[("app", Some(&main)), ("lib", Some(&lib)), ("tools", None)]),
            format!("gate: remote back commits: app {main}, lib {lib}, tools none")
        );
        assert_eq!(
            back_commits_line(&[("app", None), ("lib", None)]),
            "gate: remote back commits: app none, lib none"
        );
        assert_eq!(BACK_COMMITS_FAILED, "gate: remote back commits: failed");
        assert_eq!(back_none_line("0123456789abcdef"), "gate-remote-back-none: 0123456789abcdef");
    }

    #[test]
    fn the_preflight_lines_are_the_bytes_both_boxes_say() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(version_line(), format!("gate: remote version {}", super::build_version()));
        assert_eq!(
            warm_line(Some(hash)),
            "gate: remote warm 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        assert_eq!(warm_line(None), "gate: remote warm none");
        assert_eq!(created_line(r"D:\gate-remote\app.git"), r"gate: remote created D:\gate-remote\app.git");
        assert_eq!(sdks_line("8.0.415,9.0.100"), "gate: remote sdks 8.0.415,9.0.100");
        assert_eq!(NEW_WORK_TREE, "gate: remote new work tree");
        assert_eq!(BACK_COMMITS_FAILED, "gate: remote back commits: failed");
    }

    #[test]
    fn the_eight_run_probes_are_pinned() {
        assert_eq!(runs_probe("rust"), Some(("rustc", &["--version"][..])));
        assert_eq!(runs_probe("cargo-nextest"), Some(("cargo-nextest", &["nextest", "--version"][..])));
        assert_eq!(runs_probe("node"), Some(("node", &["--version"][..])));
        assert_eq!(runs_probe("pnpm"), Some(("pnpm", &["--version"][..])));
        assert_eq!(runs_probe("pwsh"), Some(("pwsh", &["--version"][..])));
        assert_eq!(runs_probe("ffmpeg"), Some(("ffmpeg", &["-version"][..])));
        assert_eq!(runs_probe("git-lfs"), Some(("git-lfs", &["version"][..])));
        assert_eq!(runs_probe("uv"), Some(("uv", &["--version"][..])));
        for name in ["godot", "unreal", "netfx-sdk", "nope"] {
            assert_eq!(runs_probe(name), None, "{name}");
        }
    }

    #[test]
    fn a_tool_line_says_what_the_probe_found_escaped() {
        assert_eq!(tool_line("rust", &Probed::Version("1.99.0".to_owned())), "gate: remote tool rust 1.99.0");
        assert_eq!(
            tool_line("node", &Probed::Version("24.19.0".to_owned())),
            "gate: remote tool node 24.19.0"
        );
        assert_eq!(tool_line("node", &Probed::Present), "gate: remote tool node present");
        assert_eq!(tool_line("ffmpeg", &Probed::Present), "gate: remote tool ffmpeg present");
        assert_eq!(tool_line("godot", &Probed::Missing), "gate: remote tool godot missing");
        assert_eq!(tool_line("pnpm", &Probed::Missing), "gate: remote tool pnpm missing");
        assert_eq!(
            tool_line("node", &Probed::Skipped("no answer in 10 s".to_owned())),
            "gate: remote tool node skipped: no answer in 10 s"
        );
        assert_eq!(
            tool_line("x\u{1b}", &Probed::Skipped("unknown\ntool".to_owned())),
            r"gate: remote tool x\u{1b} skipped: unknown\ntool"
        );
        assert_eq!(
            tool_line("a\nb", &Probed::Skipped("why\r".to_owned())),
            r"gate: remote tool a\nb skipped: why\r",
            "a name and a reason from outside are escaped"
        );
    }

    #[test]
    fn a_user_tool_line_says_the_recorded_fingerprint_or_missing() {
        let fingerprint = "0123456789abcdef".repeat(4);
        assert_eq!(
            super::user_tool_line("~/.claude/tools/mock-three", Some(&fingerprint)),
            format!("gate: remote user tool ~/.claude/tools/mock-three {fingerprint}")
        );
        assert_eq!(
            super::user_tool_line("~/.claude/tools/mock-three", None),
            "gate: remote user tool ~/.claude/tools/mock-three missing"
        );
        assert!(super::user_tool_line("~/t", None).starts_with(super::USER_TOOL_PREFIX));
    }

    #[test]
    fn a_user_tool_line_escapes_its_path() {
        assert_eq!(
            super::user_tool_line("~/a b\u{1b}c", None),
            r"gate: remote user tool ~/a b\u{1b}c missing",
            "a path from outside is escaped"
        );
    }

    #[test]
    fn a_probe_that_ran_reads_its_version_or_is_present() {
        assert_eq!(
            probed(true, b"rustc 1.99.0 (abc 2026-09-28)\n", b""),
            Probed::Version("1.99.0".to_owned())
        );
        assert_eq!(
            probed(true, b"git-lfs/3.8.0 (GitHub; darwin arm64; go 1.24.4)\n", b""),
            Probed::Version("3.8.0".to_owned())
        );
        assert_eq!(
            probed(true, b"", b"PowerShell 7.6.6\n"),
            Probed::Version("7.6.6".to_owned()),
            "stderr when stdout is blank"
        );
        assert_eq!(probed(true, b"no version\n", b""), Probed::Present);
        assert_eq!(probed(false, b"v24.19.0\n", b""), Probed::Present, "a non-zero exit is present");
    }
}
