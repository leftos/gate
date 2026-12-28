//! The builder's own slot pool, as both boxes judge it: the count file `{root}/slots.json`, the claim each held slot
//! `{root}/slots/{n}.json` carries, the choice of a slot given how each one is judged, the holder text a hold may
//! carry, and the lines a full builder and a hold say. Nothing here touches the operating system; each box reads and
//! writes its own `slots` folder and judges each claim's life (a session claim by the drain's session rule and, for a
//! critical one, its age ([`critical_dead`]), a hold claim by its `{n}.lock` held open), then calls these.
//!
//! A measuring run takes the whole builder with a critical claim: while one is live no other session and no hold gets a
//! slot, and it gets the builder only once no other claim is live ([`decided`]).

use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Map, Value, json};

use crate::drain::{MOST_COMMAND_CHARS, MOST_NAME_CHARS};
use crate::{Refusal, escaped, is_session_id};

/// The count file beneath the work root.
pub const COUNT_FILE: &str = "slots.json";
/// The folder of claims and hold locks beneath the work root.
pub const SLOTS: &str = "slots";
/// The most slots a count file may give.
pub const MOST_SLOTS: u32 = 64;
/// The index a critical claim is written at, past every index a count gives, the highest of which is 63.
pub const CRITICAL_SLOT: usize = 64;
/// How long a critical run may hold a builder, from when it got it.
pub const CRITICAL_LIMIT: Duration = Duration::from_mins(10);
/// How long after it got the builder a critical claim is dead, whether or not its session is live.
pub const CRITICAL_DEAD: Duration = Duration::from_mins(11);
/// The most names the going line gives ([`going_line`]).
const MOST_GOING: usize = 5;
/// How the going line names a desktop hold.
const DESKTOP_GOING: &str = "the desktop, held by an agent";
/// How the going line names a slot whose lock is held and whose claim does not read.
const UNREAD_GOING: &str = "a hold whose claim does not read";
/// How long a hold with no free slot waits between its looks.
pub const HOLD_POLL: Duration = Duration::from_secs(5);
/// How many of a hold's looks pass between its waiting lines: one line each 30 s at [`HOLD_POLL`].
pub const HOLD_LINE_POLLS: u64 = 6;
/// The line a hold says when the builder has no count file.
pub const NO_COUNT_LINE: &str = "gate box: this builder has no slot count; run gate push";

/// The file name of slot `n`'s claim.
#[must_use]
pub fn claim_name(n: usize) -> String {
    format!("{n}.json")
}

/// The slot whose claim is named `name`: `n` only for a name equal to [`claim_name`] of `n`, case-sensitive, so a name
/// no box writes (`00.json`, `0.JSON`) is no claim. The Windows box, whose judge reads a claim's name in any case, lowers
/// the name's ASCII case first.
#[must_use]
pub fn claim_index(name: &str) -> Option<usize> {
    let n: usize = name.strip_suffix(".json")?.parse().ok()?;
    (claim_name(n) == name).then_some(n)
}

/// The file name of slot `n`'s hold lock, which a hold keeps open, shared with no one, while it lives.
#[must_use]
pub fn lock_name(n: usize) -> String {
    format!("{n}.lock")
}

/// The slot count the count file's text `text` gives (`{"v":1,"slots":N}`, `1 <= N <= MOST_SLOTS`).
///
/// # Errors
///
/// Why the text is no count file.
pub fn count_of(text: &str) -> Result<u32, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| format!("it is not JSON: {error}"))?;
    let object = value.as_object().ok_or("it is not a JSON object")?;
    if object.get("v").and_then(Value::as_u64) != Some(1) {
        return Err("its v is not 1".to_owned());
    }
    match object.get("slots").and_then(Value::as_u64) {
        Some(slots) if (1..=u64::from(MOST_SLOTS)).contains(&slots) => Ok(u32::try_from(slots).unwrap_or(MOST_SLOTS)),
        _ => Err(format!("its slots is not a whole number from 1 to {MOST_SLOTS}")),
    }
}

/// The line a box says of a count file that cannot be read or is malformed, which then counts as no file.
#[must_use]
pub fn unread_count_line(why: &str) -> String {
    format!("gate box: the builder's slot count cannot be read, so it takes no slot: {}", escaped(why))
}

/// A slot held by a routed run's drain session, live while that session is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionClaim {
    /// The drain session.
    pub session: String,
    /// The PC's host name, at most [`MOST_NAME_CHARS`] characters.
    pub pc: String,
    /// The run's repository, at most [`MOST_NAME_CHARS`] characters.
    pub repo: String,
    /// The run's command, at most [`MOST_COMMAND_CHARS`] characters.
    pub command: String,
    /// When it was taken, in UTC.
    pub taken: String,
    /// Whether it is an ordinary run's or a critical one's.
    pub kind: SessionKind,
}

/// What a session claim holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionKind {
    /// One slot.
    Ordinary,
    /// The whole builder, for a measuring run.
    Critical {
        /// When it got the builder, in UTC; `None` while it waits for the work still going.
        admitted: Option<String>,
    },
}

impl SessionClaim {
    /// The ordinary claim of `session`, its texts capped as the drain caps a session record's.
    #[must_use]
    pub fn capped(session: &str, pc: &str, repo: &str, command: &str, taken: &str) -> SessionClaim {
        SessionClaim {
            session: session.to_owned(),
            pc: capped(pc, MOST_NAME_CHARS),
            repo: capped(repo, MOST_NAME_CHARS),
            command: capped(command, MOST_COMMAND_CHARS),
            taken: taken.to_owned(),
            kind: SessionKind::Ordinary,
        }
    }

    /// This claim as a critical one that has not got the builder.
    #[must_use]
    pub fn critical(self) -> SessionClaim {
        SessionClaim {
            kind: SessionKind::Critical { admitted: None },
            ..self
        }
    }

    /// Whether it is a critical one.
    #[must_use]
    pub fn is_critical(&self) -> bool {
        matches!(self.kind, SessionKind::Critical { .. })
    }

    /// When a critical one got the builder; `None` for one that has not, and for an ordinary one.
    #[must_use]
    pub fn admitted(&self) -> Option<&str> {
        match &self.kind {
            SessionKind::Critical { admitted } => admitted.as_deref(),
            SessionKind::Ordinary => None,
        }
    }

    /// The session claim the claim file's JSON `value` gives. Else why it is none.
    fn of(value: &Value) -> Result<SessionClaim, String> {
        let session = text_of(value, "session")?;
        if !is_session_id(&session) {
            return Err("its session is not a session id".to_owned());
        }
        Ok(SessionClaim {
            session,
            pc: text_of(value, "pc")?,
            repo: text_of(value, "repo")?,
            command: text_of(value, "command")?,
            taken: text_of(value, "taken")?,
            kind: SessionKind::of(value)?,
        })
    }

    /// Adds the fields only a critical claim has to its JSON `fields`: `critical`, and `admitted` once it got the
    /// builder.
    fn marked(&self, fields: &mut Map<String, Value>) {
        if self.is_critical() {
            fields.insert("critical".to_owned(), json!(true));
        }
        if let Some(admitted) = self.admitted() {
            fields.insert("admitted".to_owned(), json!(admitted));
        }
    }
}

impl SessionKind {
    /// The kind the session claim's JSON `value` gives: ordinary without `critical` or with a false one. Else why not.
    fn of(value: &Value) -> Result<SessionKind, String> {
        match value.get("critical") {
            None | Some(Value::Bool(false)) => Ok(SessionKind::Ordinary),
            Some(Value::Bool(true)) => Ok(SessionKind::Critical {
                admitted: match value.get("admitted") {
                    None => None,
                    Some(_) => Some(text_of(value, "admitted")?),
                },
            }),
            Some(_) => Err("its critical is not true or false".to_owned()),
        }
    }
}

/// The text the claim's JSON `value` gives at `key`. Else why not.
fn text_of(value: &Value, key: &str) -> Result<String, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("its {key} is not text"))
}

/// A slot held by `gate box hold`, live while its hold keeps the slot's lock open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldClaim {
    /// The holder's text ([`holder_refusal`]).
    pub holder: String,
    /// The hold's ceiling, in seconds above 0.
    pub ceiling: u64,
    /// The hold's process id, above 0.
    pub pid: u32,
    /// When it started, in UTC.
    pub started: String,
}

/// What a slot's claim says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Claim {
    /// A routed run's session holds it.
    Session(SessionClaim),
    /// A hold holds it.
    Hold(HoldClaim),
}

impl Claim {
    /// How a line names who holds it: a session claim by its repository, then its command when it has one; a hold by
    /// its holder. Each is cut and escaped.
    pub(crate) fn named(&self) -> String {
        match self {
            Claim::Session(claim) => with_command(said(&claim.repo, MOST_NAME_CHARS), claim),
            Claim::Hold(hold) => said(&hold.holder, MOST_COMMAND_CHARS),
        }
    }

    /// The claim the text `text` gives.
    ///
    /// # Errors
    ///
    /// Why the text is no claim: not a JSON object, a `v` that is not 1, a `kind` that is neither `session` nor
    /// `hold`, or a field of its kind missing or of the wrong form.
    pub fn of(text: &str) -> Result<Claim, String> {
        let value: Value = serde_json::from_str(text).map_err(|error| format!("it is not JSON: {error}"))?;
        if !value.is_object() {
            return Err("it is not a JSON object".to_owned());
        }
        if value.get("v").and_then(Value::as_u64) != Some(1) {
            return Err("its v is not 1".to_owned());
        }
        match value.get("kind").and_then(Value::as_str) {
            Some("session") => SessionClaim::of(&value).map(Claim::Session),
            Some("hold") => {
                let holder = text_of(&value, "holder")?;
                if let Some(why) = holder_refusal(&holder) {
                    return Err(format!("its holder {why}"));
                }
                let ceiling = value
                    .get("ceiling")
                    .and_then(Value::as_u64)
                    .filter(|ceiling| *ceiling > 0)
                    .ok_or("its ceiling is not a whole number of seconds above 0")?;
                let pid = value
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|pid| u32::try_from(pid).ok())
                    .filter(|pid| *pid > 0)
                    .ok_or("its pid is not a process id above 0")?;
                Ok(Claim::Hold(HoldClaim {
                    holder,
                    ceiling,
                    pid,
                    started: text_of(&value, "started")?,
                }))
            }
            _ => Err("its kind is not session or hold".to_owned()),
        }
    }

    /// The claim as its file holds it, one compact JSON object.
    #[must_use]
    pub fn text(&self) -> String {
        let mut value = match self {
            Claim::Session(claim) => json!({
                "v": 1,
                "kind": "session",
                "session": claim.session,
                "pc": claim.pc,
                "repo": claim.repo,
                "command": claim.command,
                "taken": claim.taken,
            }),
            Claim::Hold(claim) => json!({
                "v": 1,
                "kind": "hold",
                "holder": claim.holder,
                "ceiling": claim.ceiling,
                "pid": claim.pid,
                "started": claim.started,
            }),
        };
        if let (Claim::Session(claim), Some(fields)) = (self, value.as_object_mut()) {
            claim.marked(fields);
        }
        value.to_string()
    }

    /// The session it names, for a session claim.
    #[must_use]
    pub fn session(&self) -> Option<&str> {
        match self {
            Claim::Session(claim) => Some(&claim.session),
            Claim::Hold(_) => None,
        }
    }

    /// Whether it is live at `now`, its slot's lock `held` or not and `session_live` saying whether a session is: a critical
    /// one while its session is and it is not too old ([`critical_dead`]); any other while the lock is held or its session
    /// is live.
    ///
    /// # Errors
    ///
    /// Why its session could not be judged.
    pub fn live(&self, held: bool, now: Timestamp, session_live: impl FnOnce(&str) -> Result<bool, String>) -> Result<bool, String> {
        if self.critical().is_some_and(|critical| critical_dead(critical, now)) {
            return Ok(false);
        }
        if held && self.critical().is_none() {
            return Ok(true);
        }
        self.session().map_or(Ok(false), session_live)
    }

    /// The session claim it is, for a critical one.
    #[must_use]
    pub fn critical(&self) -> Option<&SessionClaim> {
        match self {
            Claim::Session(claim) if claim.is_critical() => Some(claim),
            Claim::Session(_) | Claim::Hold(_) => None,
        }
    }
}

/// Whether the critical claim `claim` is dead at `now` whatever its session: it got the builder more than
/// [`CRITICAL_DEAD`] before or after `now`, or says no time it got it at. One still waiting for the builder is not.
#[must_use]
pub fn critical_dead(claim: &SessionClaim, now: Timestamp) -> bool {
    claim.admitted().is_some_and(|admitted| {
        admitted
            .parse::<Timestamp>()
            .map_or(true, |admitted| now.duration_since(admitted).unsigned_abs() > CRITICAL_DEAD)
    })
}

/// What is left at `now` of the `limit` a critical run that got its builder at `admitted` may hold it: the whole of it
/// for a time still to come, and none for a text that is no time.
#[must_use]
pub fn critical_left(admitted: &str, now: Timestamp, limit: Duration) -> Duration {
    admitted.parse::<Timestamp>().map_or(Duration::ZERO, |admitted| {
        let held = Duration::try_from(now.duration_since(admitted)).unwrap_or(Duration::ZERO);
        limit.saturating_sub(held)
    })
}

/// The end of a critical run's command, in wall time from its start, whatever the load: the earlier of its own timeout
/// and the end of its hold of the builder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wall {
    /// How long the command may run.
    pub limit: Duration,
    /// Whether the hold's end is the earlier.
    pub of_hold: bool,
}

impl Wall {
    /// The end of a command with the ceiling `timeout`, in seconds, in a run that may hold the builder for `left` more.
    #[must_use]
    pub fn of(timeout: Option<u64>, left: Duration) -> Wall {
        match timeout.map(Duration::from_secs) {
            Some(timeout) if timeout <= left => Wall {
                limit: timeout,
                of_hold: false,
            },
            _ => Wall { limit: left, of_hold: true },
        }
    }

    /// Its limit in whole seconds, a part of one counted whole.
    #[must_use]
    pub fn seconds(self) -> u64 {
        self.limit.as_secs() + u64::from(self.limit.subsec_nanos() > 0)
    }

    /// The kill line of the command `spoken` ended here after `ran`, the machine `free_percent` free on average:
    /// `gate-watchdog`'s line of a ceiling kill without its load-adjusted time, naming the builder as `host`, or none
    /// when that is empty. Both texts are given escaped.
    #[must_use]
    pub fn kill_line(self, ran: Duration, free_percent: f64, spoken: &str, host: &str) -> String {
        let place = if host.is_empty() { String::new() } else { format!(" on {host}") };
        format!(
            "gate: TIMED OUT{place} after {} s (wall {} s, machine free {free_percent}% on average); killed {spoken} and its children",
            self.seconds(),
            ran.as_secs_f64().round_ties_even()
        )
    }
}

/// The first `most` characters of `text`.
fn capped(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

/// Why the holder text `holder` cannot be a hold's: empty, holding a control character, or longer than
/// [`MOST_COMMAND_CHARS`] characters; `None` when it can.
#[must_use]
pub fn holder_refusal(holder: &str) -> Option<String> {
    if holder.is_empty() {
        Some("is empty".to_owned())
    } else if holder.chars().any(char::is_control) {
        Some("holds a control character".to_owned())
    } else if holder.chars().count() > MOST_COMMAND_CHARS {
        Some(format!("is longer than {MOST_COMMAND_CHARS} characters"))
    } else {
        None
    }
}

/// The usage line of a holder text `holder` refused for `why` ([`holder_refusal`]), the text escaped.
#[must_use]
pub fn holder_line(holder: &str, why: &str) -> String {
    format!("gate box: the holder '{}' {why}", escaped(holder))
}

/// One slot as the box judged it under its lock, from a claim or lock file of its index in the `slots` folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judged {
    /// The slot's index, which may be past a count lowered since its claim was taken.
    pub n: usize,
    /// Whether its claim is live; a slot with no claim, or a dead one, is not.
    pub live: bool,
    /// The session its live claim names, for a session claim.
    pub session: Option<String>,
}

/// What a taker gets from the slots as judged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    /// The session already holds this slot, and keeps it.
    Kept(usize),
    /// This slot is free, the lowest one that is.
    Free(usize),
    /// Every slot is held, `held` of them.
    Full {
        /// How many are held.
        held: usize,
    },
}

/// The slot a taker of `session` (none for a hold) gets of `count` from `slots`, every slot the box judged whatever its
/// index: a slot the session's live claim already holds, at any index; else, while fewer than `count` claims are live
/// (each counts, a claim past a lowered count too), the lowest index below `count` with no live claim; else none.
#[must_use]
pub fn chosen(slots: &[Judged], count: u32, session: Option<&str>) -> Take {
    if let Some(session) = session
        && let Some(own) = slots.iter().find(|slot| slot.live && slot.session.as_deref() == Some(session))
    {
        return Take::Kept(own.n);
    }
    let held = slots.iter().filter(|slot| slot.live).count();
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    if held >= count {
        return Take::Full { held };
    }
    // Fewer live claims than the count leave an index below it with none.
    match (0..count).find(|n| !slots.iter().any(|slot| slot.live && slot.n == *n)) {
        Some(free) => Take::Free(free),
        None => Take::Full { held },
    }
}

/// One slot found live: its lock is held, or its claim's session is live and the claim itself not dead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Live {
    /// The slot's index.
    pub n: usize,
    /// Its claim; `None` for a held lock with no live claim that reads.
    pub claim: Option<Claim>,
}

impl Live {
    /// The critical claim it is.
    fn critical(&self) -> Option<&SessionClaim> {
        self.claim.as_ref()?.critical()
    }

    /// The session its claim names.
    fn session(&self) -> Option<&str> {
        self.claim.as_ref()?.session()
    }

    /// How the going line names it.
    fn name(&self) -> String {
        self.claim.as_ref().map_or_else(|| UNREAD_GOING.to_owned(), Claim::named)
    }
}

/// What holds a builder, as one judge found it under its lock, every dead claim removed and left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pool {
    /// Its live slots, by index.
    pub live: Vec<Live>,
    /// How many desktop holds are live.
    pub desktops: usize,
}

impl Pool {
    /// The critical claim that stands.
    #[must_use]
    pub fn critical(&self) -> Option<&SessionClaim> {
        self.live.iter().find_map(Live::critical)
    }

    /// This pool, each ordinary session claim that names no command, as one a preflight made, given the one its session's
    /// record has by now, which `command_of` reads, empty for none: what [`going_line`] names it by.
    ///
    /// # Errors
    ///
    /// Why a record could not be read.
    pub fn with_commands(mut self, command_of: impl Fn(&str) -> Result<String, String>) -> Result<Pool, String> {
        for slot in &mut self.live {
            if let Some(Claim::Session(claim)) = &mut slot.claim
                && !claim.is_critical()
                && claim.command.is_empty()
            {
                claim.command = command_of(&claim.session)?;
            }
        }
        Ok(self)
    }

    /// The critical claim of a session other than `session`.
    fn critical_of_another(&self, session: &str) -> Option<&SessionClaim> {
        self.live.iter().filter_map(Live::critical).find(|claim| claim.session != session)
    }

    /// How the going line names all that is still going but the claims of `session`: the slots by index, then the
    /// desktop holds.
    fn going(&self, session: &str) -> Vec<String> {
        self.live
            .iter()
            .filter(|slot| slot.session() != Some(session))
            .map(Live::name)
            .chain(std::iter::repeat_n(DESKTOP_GOING.to_owned(), self.desktops))
            .collect()
    }

    /// The slot [`chosen`] gives a taker of `session` of `count`.
    fn chosen(&self, count: u32, session: Option<&str>) -> Decision {
        let judged: Vec<Judged> = self
            .live
            .iter()
            .map(|slot| Judged {
                n: slot.n,
                live: true,
                session: slot.session().map(str::to_owned),
            })
            .collect();
        match chosen(&judged, count, session) {
            Take::Kept(n) => Decision::Kept(n),
            Take::Free(n) => Decision::Free(n),
            Take::Full { held } => Decision::Full { held, count },
        }
    }
}

/// Who asks for a slot, or for the whole builder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asker<'a> {
    /// An ordinary run's session, by its id.
    Session(&'a str),
    /// A critical run's session, by the claim it would make now ([`SessionClaim::critical`]), whose `taken` is the time
    /// it gets the builder at.
    Critical(&'a SessionClaim),
    /// A hold.
    Hold,
}

/// What an asker gets ([`decided`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The session already holds this slot, and keeps it.
    Kept(usize),
    /// This slot is free, the lowest one that is.
    Free(usize),
    /// Every slot is held, `held` of `count`.
    Full {
        /// How many are held.
        held: usize,
        /// How many there are.
        count: u32,
    },
    /// The builder counts no slots, so an ordinary asker needs none.
    Unneeded,
    /// The critical session has the builder.
    Admitted {
        /// Its claim, saying when it got the builder.
        claim: SessionClaim,
        /// The slot `claim` is to be written at; `None` when it stands so already.
        at: Option<usize>,
    },
    /// This other session's critical claim holds the builder.
    Critical(SessionClaim),
    /// The critical session waits for the work still going.
    Going {
        /// How the going line names each ([`going_line`]).
        names: Vec<String>,
        /// The slot its own claim, without the builder yet, is to be written at, so no new work starts; `None` when it
        /// has one, or may write none beside a live desktop hold.
        at: Option<usize>,
    },
    /// The builder has no slot count that reads, so it takes no critical run.
    Uncounted,
}

/// What a session that was let go on holds ([`Decision::taken`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Taken {
    /// Whether it holds a claim, which its run's end lets go.
    pub holds: bool,
    /// When a critical one got the builder, in UTC, as its claim says.
    pub admitted: Option<String>,
}

impl Decision {
    /// The claim it says to write and the slot it goes at, `fresh` being the one its session would make now.
    #[must_use]
    pub fn to_write<'a>(&'a self, fresh: &'a SessionClaim) -> Option<(usize, &'a SessionClaim)> {
        match self {
            Decision::Free(n) | Decision::Going { at: Some(n), .. } => Some((*n, fresh)),
            Decision::Admitted { claim, at: Some(n) } => Some((*n, claim)),
            _ => None,
        }
    }

    /// The refusal it is, and the line said after its tag; `None` for one that lets the session go on.
    #[must_use]
    pub fn refusal(&self) -> Option<(Refusal, String)> {
        match self {
            Decision::Full { held, count } => Some((Refusal::Full, full_line(*held, *count))),
            Decision::Critical(claim) => Some((Refusal::Critical, critical_line(claim))),
            Decision::Going { names, .. } => Some((Refusal::Going, going_line(names))),
            Decision::Uncounted => Some((Refusal::Uncounted, UNCOUNTED_LINE.to_owned())),
            Decision::Kept(_) | Decision::Free(_) | Decision::Unneeded | Decision::Admitted { .. } => None,
        }
    }

    /// What the session it let go on holds.
    #[must_use]
    pub fn taken(&self) -> Taken {
        Taken {
            holds: !matches!(self, Decision::Unneeded),
            admitted: match self {
                Decision::Admitted { claim, .. } => claim.admitted().map(str::to_owned),
                _ => None,
            },
        }
    }
}

/// What `asker` gets of the builder whose slots are `pool` and whose count is `count`, `None` with none that reads. An
/// ordinary session keeps a live claim of its own; else another's critical claim refuses it and a hold, whatever the
/// count; else [`chosen`] says. A critical session needs a count and no other's critical claim, and then gets the
/// builder once nothing but its own claims is live.
#[must_use]
pub fn decided(asker: Asker<'_>, pool: &Pool, count: Option<u32>) -> Decision {
    let session = match asker {
        Asker::Critical(fresh) => return critical_decided(fresh, pool, count),
        Asker::Session(session) => Some(session),
        Asker::Hold => None,
    };
    let own = session.and_then(|session| pool.live.iter().find(|slot| slot.session() == Some(session)));
    if let Some(own) = own {
        return Decision::Kept(own.n);
    }
    if let Some(critical) = pool.critical() {
        return Decision::Critical(critical.clone());
    }
    match count {
        Some(count) => pool.chosen(count, session),
        None => Decision::Unneeded,
    }
}

/// [`decided`] for the critical session whose claim made now is `fresh`. A claim of its own that stands keeps the time
/// it got the builder at, and takes `fresh`'s command when it names none, as a claim its preflight made does.
fn critical_decided(fresh: &SessionClaim, pool: &Pool, count: Option<u32>) -> Decision {
    if count.is_none() {
        return Decision::Uncounted;
    }
    if let Some(other) = pool.critical_of_another(&fresh.session) {
        return Decision::Critical(other.clone());
    }
    let own = pool.live.iter().find_map(|slot| Some((slot.n, slot.critical()?)));
    let names = pool.going(&fresh.session);
    if !names.is_empty() {
        let taken = pool.live.iter().any(|slot| slot.n == CRITICAL_SLOT);
        let writes = own.is_none() && pool.desktops == 0 && !taken;
        return Decision::Going {
            names,
            at: writes.then_some(CRITICAL_SLOT),
        };
    }
    let (n, stood) = own.unwrap_or((CRITICAL_SLOT, fresh));
    let claim = SessionClaim {
        command: if stood.command.is_empty() { &fresh.command } else { &stood.command }.clone(),
        kind: SessionKind::Critical {
            admitted: Some(stood.admitted().unwrap_or(&fresh.taken).to_owned()),
        },
        ..stood.clone()
    };
    let stands = own.is_some_and(|(_, own)| *own == claim);
    Decision::Admitted {
        claim,
        at: (!stands).then_some(n),
    }
}

/// `text` as a line says it: its first `most` characters, escaped.
fn said(text: &str, most: usize) -> String {
    escaped(&capped(text, most))
}

/// `text`, then `: ` and the command of `claim`; `text` alone for a claim that names none, as one a preflight made.
fn with_command(text: String, claim: &SessionClaim) -> String {
    if claim.command.is_empty() {
        text
    } else {
        format!("{text}: {}", said(&claim.command, MOST_COMMAND_CHARS))
    }
}

/// The line after a `critical` refusal tag: the critical claim `claim` holds the builder.
#[must_use]
pub fn critical_line(claim: &SessionClaim) -> String {
    let (repo, taken) = (said(&claim.repo, MOST_NAME_CHARS), said(&claim.taken, MOST_NAME_CHARS));
    with_command(format!("gate: remote builder is held for a measuring run of {repo} since {taken}"), claim)
}

/// The line after a `going` refusal tag: what is still going, `names` ([`Decision::Going`]), the first [`MOST_GOING`]
/// of them named.
#[must_use]
pub fn going_line(names: &[String]) -> String {
    let shown = names.get(..MOST_GOING).unwrap_or(names);
    let more = match names.len() - shown.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!(
        "gate: waiting for the builder to empty: {} still going: {}{more}",
        names.len(),
        shown.join("; ")
    )
}

/// The line after an `uncounted` refusal tag.
pub const UNCOUNTED_LINE: &str = "gate: a critical run needs the builder's slot count; run gate push";

/// The line a hold waiting behind the critical claim `claim` says.
#[must_use]
pub fn hold_behind_line(claim: &SessionClaim) -> String {
    let repo = said(&claim.repo, MOST_NAME_CHARS);
    format!("gate: waiting for a builder slot: held for a measuring run of {repo}")
}

/// The line a desktop hold waiting behind the critical claim `claim` says.
#[must_use]
pub fn desktop_behind_line(claim: &SessionClaim) -> String {
    let repo = said(&claim.repo, MOST_NAME_CHARS);
    format!("gate: desktop hold: waiting for a measuring run of {repo} to end")
}

/// The line said first of a critical run's command ended because its hold of the builder reached [`CRITICAL_LIMIT`].
#[must_use]
pub fn limit_ended_line() -> String {
    format!("gate: a critical run may hold a builder for {} s; ended", CRITICAL_LIMIT.as_secs())
}

/// The line of a critical run whose hold of the builder reached [`CRITICAL_LIMIT`] before its command started.
#[must_use]
pub fn limit_passed_line() -> String {
    format!(
        "gate: a critical run may hold a builder for {} s; they passed before the command started",
        CRITICAL_LIMIT.as_secs()
    )
}

/// The line after a `full` refusal tag: `held` of `slots` slots are held.
#[must_use]
pub fn full_line(held: usize, slots: u32) -> String {
    format!("gate: remote builder is full: {held} of {slots} slots held")
}

/// The line a waiting hold says: `held` of `slots` slots are held.
#[must_use]
pub fn waiting_line(held: usize, slots: u32) -> String {
    format!("gate: waiting for a builder slot: {held} of {slots} held")
}

/// The line a hold says when its ceiling of `seconds` ended it.
#[must_use]
pub fn ceiling_line(seconds: u64) -> String {
    format!("gate: hold ended at its ceiling of {seconds} s")
}

/// The most bytes a box slots line holds, its line end aside: the PC client's cap on any one line of a call, past which
/// it cuts the call as too long.
pub const MOST_LINE_BYTES: usize = 64 * 1024;

/// What every preflight's line of the builder's own slots starts with, its JSON body after it ([`BoxSlots::line`]).
pub const BOX_SLOTS_LINE: &str = "gate: remote box slots ";

/// One claim in the builder's `slots` folder, as a look found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// The slot's index, from its claim's file name.
    pub slot: usize,
    /// What its claim says.
    pub claim: Claim,
}

/// The builder's own slots as a preflight looks at them, without the drain lock and judging no claim: a dead claim is
/// still there until a taker removes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxSlots {
    /// The box's clock when it looked, in UTC.
    pub now: String,
    /// The count file's slot count; `None` with no count file or one that does not read.
    pub count: Option<u32>,
    /// Why the count file did not read, for one that is there.
    pub count_problem: Option<String>,
    /// How many claim files did not read or are no claim.
    pub unreadable: usize,
    /// How many claims that read are left out of `holders`: past the first [`MOST_SLOTS`], or past what fits the line.
    pub more: usize,
    /// The claims that read, by slot, at most [`MOST_SLOTS`] of them and no more than fit in [`MOST_LINE_BYTES`].
    pub holders: Vec<Holder>,
}

impl BoxSlots {
    /// The look at `now` of the count `count` read ([`count_of`], `Err` with why the file is there and did not read) and
    /// the `claims` read, each its slot and its file's text, `None` for one that could not be read: a claim that does
    /// not read is counted unreadable, the rest are its holders, by slot, the first [`MOST_SLOTS`] of them kept, fewer
    /// when their line would pass [`MOST_LINE_BYTES`], and the rest counted as `more`.
    #[must_use]
    pub fn looked(now: &str, count: Result<Option<u32>, String>, claims: Vec<(usize, Option<String>)>) -> BoxSlots {
        let (count, count_problem) = match count {
            Ok(count) => (count, None),
            Err(why) => (None, Some(why)),
        };
        let mut holders = Vec::new();
        let mut unreadable = 0;
        for (slot, text) in claims {
            match text.and_then(|text| Claim::of(&text).ok()) {
                Some(claim) => holders.push(Holder { slot, claim }),
                None => unreadable += 1,
            }
        }
        holders.sort_by_key(|holder| holder.slot);
        let most = usize::try_from(MOST_SLOTS).unwrap_or(usize::MAX);
        let more = holders.len().saturating_sub(most);
        holders.truncate(most);
        BoxSlots {
            now: now.to_owned(),
            count,
            count_problem,
            unreadable,
            more,
            holders,
        }
        .fitted()
    }

    /// The look with only as many of its holders, from the first, as keep its line within [`MOST_LINE_BYTES`], the
    /// rest counted into `more`.
    fn fitted(mut self) -> BoxSlots {
        let holders = std::mem::take(&mut self.holders);
        let total = self.more.saturating_add(holders.len());
        // The line with no holder and the longest `more` it can say, then each holder's JSON and its comma.
        let bare = BoxSlots { more: total, ..self.clone() };
        let mut length = bare.line().len();
        for holder in holders {
            let added = holder_value(&holder).to_string().len() + usize::from(!self.holders.is_empty());
            if length.saturating_add(added) > MOST_LINE_BYTES {
                break;
            }
            length += added;
            self.holders.push(holder);
        }
        self.more = total - self.holders.len();
        self
    }

    /// The line a preflight says of the look: [`BOX_SLOTS_LINE`], then one compact JSON object,
    /// `{"v":1,"now":..,"count":N|null,"countProblem":..,"unreadable":N,"more":N,"holders":[..]}`, `countProblem` only
    /// for a count file that did not read, `unreadable` and `more` only when not 0; each holder its claim's fields after
    /// its `slot`, in the look's order, a hold's `pid` as `builderPid`, each `pc` and `repo` cut to [`MOST_NAME_CHARS`]
    /// characters and each `command` and `holder` to [`MOST_COMMAND_CHARS`].
    #[must_use]
    pub fn line(&self) -> String {
        let mut body = serde_json::Map::new();
        body.insert("v".to_owned(), json!(1));
        body.insert("now".to_owned(), json!(self.now));
        body.insert("count".to_owned(), json!(self.count));
        if let Some(problem) = &self.count_problem {
            body.insert("countProblem".to_owned(), json!(problem));
        }
        if self.unreadable > 0 {
            body.insert("unreadable".to_owned(), json!(self.unreadable));
        }
        if self.more > 0 {
            body.insert("more".to_owned(), json!(self.more));
        }
        body.insert("holders".to_owned(), self.holders.iter().map(holder_value).collect());
        format!("{BOX_SLOTS_LINE}{}", Value::Object(body))
    }

    /// The look the line `line` says ([`BoxSlots::line`]).
    ///
    /// # Errors
    ///
    /// Why the line is no box slots line: another start, a body that is not a JSON object, a `v` that is not 1, or a
    /// field missing or of the wrong form, a holder's named by its place in the list.
    pub fn of_line(line: &str) -> Result<BoxSlots, String> {
        let text = line
            .strip_prefix(BOX_SLOTS_LINE)
            .ok_or_else(|| format!("it does not start with '{BOX_SLOTS_LINE}'"))?;
        let value: Value = serde_json::from_str(text).map_err(|error| format!("it is not JSON: {error}"))?;
        let body = value.as_object().ok_or("it is not a JSON object")?;
        if body.get("v").and_then(Value::as_u64) != Some(1) {
            return Err("its v is not 1".to_owned());
        }
        let now = body.get("now").and_then(Value::as_str).ok_or("its now is not text")?.to_owned();
        let count = match body.get("count") {
            Some(Value::Null) => None,
            Some(count) => Some(count_value(count)?),
            None => return Err(count_refusal()),
        };
        let count_problem = match body.get("countProblem") {
            None => None,
            Some(problem) => Some(problem.as_str().ok_or("its countProblem is not text")?.to_owned()),
        };
        let unreadable = whole_or_none(body, "unreadable")?;
        let more = whole_or_none(body, "more")?;
        let listed = body.get("holders").and_then(Value::as_array).ok_or("its holders is not a list")?;
        let holders = listed
            .iter()
            .enumerate()
            .map(|(at, holder)| holder_of(at, holder))
            .collect::<Result<_, _>>()?;
        Ok(BoxSlots {
            now,
            count,
            count_problem,
            unreadable,
            more,
            holders,
        })
    }
}

/// The whole number `body` gives at `key`, 0 when it has none. Else why not.
fn whole_or_none(body: &serde_json::Map<String, Value>, key: &str) -> Result<usize, String> {
    match body.get(key) {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| format!("its {key} is not a whole number")),
    }
}

/// Why a box slots line's `count` is refused.
fn count_refusal() -> String {
    format!("its count is not null or a whole number from 1 to {MOST_SLOTS}")
}

/// The slot count `value` gives, `1 <= N <= MOST_SLOTS`; else [`count_refusal`].
fn count_value(value: &Value) -> Result<u32, String> {
    value
        .as_u64()
        .filter(|count| (1..=u64::from(MOST_SLOTS)).contains(count))
        .and_then(|count| u32::try_from(count).ok())
        .ok_or_else(count_refusal)
}

/// The JSON of `holder` in a box slots line: its `slot`, then its claim's fields but `v`, a hold's `pid` as
/// `builderPid`, its `pc` and `repo` cut to [`MOST_NAME_CHARS`] characters and its `command` or `holder` to
/// [`MOST_COMMAND_CHARS`], as a claim's writer cuts them; a critical claim's `critical` and `admitted` as its file has
/// them.
fn holder_value(holder: &Holder) -> Value {
    let mut value = match &holder.claim {
        Claim::Session(claim) => json!({
            "slot": holder.slot,
            "kind": "session",
            "session": claim.session,
            "pc": capped(&claim.pc, MOST_NAME_CHARS),
            "repo": capped(&claim.repo, MOST_NAME_CHARS),
            "command": capped(&claim.command, MOST_COMMAND_CHARS),
            "taken": claim.taken,
        }),
        Claim::Hold(claim) => json!({
            "slot": holder.slot,
            "kind": "hold",
            "holder": capped(&claim.holder, MOST_COMMAND_CHARS),
            "ceiling": claim.ceiling,
            "builderPid": claim.pid,
            "started": claim.started,
        }),
    };
    if let (Claim::Session(claim), Some(fields)) = (&holder.claim, value.as_object_mut()) {
        claim.marked(fields);
    }
    value
}

/// The holder at `at` in a box slots line's list, `value`, read as its claim would be ([`Claim::of`]) once its `slot`
/// is taken out and a hold's `builderPid` is read as its `pid`. Else why not, naming its place.
fn holder_of(at: usize, value: &Value) -> Result<Holder, String> {
    let mut fields = value
        .as_object()
        .cloned()
        .ok_or_else(|| format!("its holder {at} is not a JSON object"))?;
    let slot = fields
        .remove("slot")
        .and_then(|slot| slot.as_u64())
        .and_then(|slot| usize::try_from(slot).ok())
        .ok_or_else(|| format!("its holder {at} has no slot number"))?;
    if fields.get("kind").and_then(Value::as_str) == Some("hold") {
        if fields.contains_key("pid") {
            return Err(format!("its holder {at} names a pid, not a builderPid"));
        }
        let pid = fields
            .remove("builderPid")
            .filter(|pid| pid.as_u64().and_then(|pid| u32::try_from(pid).ok()).is_some_and(|pid| pid > 0))
            .ok_or_else(|| format!("its holder {at}: its builderPid is not a process id above 0"))?;
        fields.insert("pid".to_owned(), pid);
    }
    fields.insert("v".to_owned(), json!(1));
    let claim = Claim::of(&Value::Object(fields).to_string()).map_err(|why| format!("its holder {at}: {why}"))?;
    Ok(Holder { slot, claim })
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a claim the test wrote that does not read back must fail the test loudly")]
mod tests {
    use std::time::Duration;

    use jiff::Timestamp;
    use serde_json::{Value, json};

    use super::{
        Asker, BOX_SLOTS_LINE, BoxSlots, CRITICAL_LIMIT, CRITICAL_SLOT, Claim, Decision, HoldClaim, Holder, Judged, Live, MOST_LINE_BYTES,
        MOST_SLOTS, Pool, SessionClaim, SessionKind, Take, UNCOUNTED_LINE, Wall, chosen, claim_index, claim_name, count_of, critical_dead,
        critical_left, critical_line, decided, desktop_behind_line, full_line, going_line, hold_behind_line, holder_line, holder_refusal,
        limit_ended_line, limit_passed_line, lock_name, waiting_line,
    };
    use crate::drain::{MOST_COMMAND_CHARS, MOST_NAME_CHARS};

    fn session_claim() -> Value {
        json!({ "v": 1, "kind": "session", "session": "s1", "pc": "pc1", "repo": "repo1", "command": "cargo test", "taken": "2026-10-27T10:00:00Z" })
    }

    fn hold_claim() -> Value {
        json!({
            "v": 1,
            "kind": "hold",
            "holder": "github-actions repo ci/test run 7",
            "ceiling": 3600,
            "pid": 42,
            "started": "2026-10-27T10:00:00Z"
        })
    }

    /// `claim` with `key` set to `value`, or removed when `value` is `None`.
    fn with(claim: &Value, key: &str, value: Option<Value>) -> String {
        let mut changed = claim.clone();
        let object = changed.as_object_mut().expect("a claim is an object");
        match value {
            Some(value) => object.insert(key.to_owned(), value),
            None => object.remove(key),
        };
        changed.to_string()
    }

    #[test]
    fn a_count_file_gives_1_to_64_slots() {
        assert_eq!(count_of(r#"{"v":1,"slots":1}"#), Ok(1));
        assert_eq!(count_of(r#"{"v":1,"slots":64}"#), Ok(MOST_SLOTS));
        assert_eq!(count_of(r#"{"slots":3,"v":1,"note":"kept"}"#), Ok(3), "another key is ignored");
    }

    #[test]
    fn a_count_file_out_of_its_range_or_malformed_is_refused() {
        let range = "its slots is not a whole number from 1 to 64";
        for (text, why) in [
            (r#"{"v":1,"slots":0}"#, range),
            (r#"{"v":1,"slots":65}"#, range),
            (r#"{"v":1,"slots":-1}"#, range),
            (r#"{"v":1,"slots":1.5}"#, range),
            (r#"{"v":1,"slots":"2"}"#, range),
            (r#"{"v":1}"#, range),
            (r#"{"v":2,"slots":2}"#, "its v is not 1"),
            (r#"{"slots":2}"#, "its v is not 1"),
            ("[1]", "it is not a JSON object"),
        ] {
            assert_eq!(count_of(text), Err(why.to_owned()), "{text}");
        }
        assert!(count_of("").is_err_and(|why| why.starts_with("it is not JSON")));
        assert!(count_of("{\"v\":1,").is_err_and(|why| why.starts_with("it is not JSON")));
    }

    #[test]
    fn a_claim_reads_back_as_it_was_written() {
        let session = Claim::Session(SessionClaim::capped("s1", "pc1", "repo1", "cargo test", "2026-10-27T10:00:00Z"));
        let hold = Claim::Hold(HoldClaim {
            holder: "github-actions repo ci/test run 7".to_owned(),
            ceiling: 3600,
            pid: 42,
            started: "2026-10-27T10:00:00Z".to_owned(),
        });
        for claim in [&session, &hold] {
            assert_eq!(Claim::of(&claim.text()).as_ref(), Ok(claim));
        }
        assert_eq!(
            serde_json::from_str::<Value>(&session.text()).expect("JSON"),
            session_claim(),
            "the session claim's fields"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&hold.text()).expect("JSON"),
            hold_claim(),
            "the hold claim's fields"
        );
        assert_eq!(session.session(), Some("s1"));
        assert_eq!(hold.session(), None);
    }

    #[test]
    fn a_session_claim_caps_its_texts_as_the_drain_does() {
        let long = "x".repeat(MOST_COMMAND_CHARS + 5);
        let claim = SessionClaim::capped("s1", &long, &long, &long, "t");
        assert_eq!(claim.pc.chars().count(), MOST_NAME_CHARS);
        assert_eq!(claim.repo.chars().count(), MOST_NAME_CHARS);
        assert_eq!(claim.command.chars().count(), MOST_COMMAND_CHARS);
    }

    #[test]
    fn a_session_claim_with_a_field_missing_or_malformed_is_refused() {
        let claim = session_claim();
        for (key, value, why) in [
            ("v", Some(json!(2)), "its v is not 1"),
            ("v", None, "its v is not 1"),
            ("kind", Some(json!("other")), "its kind is not session or hold"),
            ("kind", None, "its kind is not session or hold"),
            ("session", Some(json!("a.b")), "its session is not a session id"),
            ("session", Some(json!("")), "its session is not a session id"),
            ("session", None, "its session is not text"),
            ("pc", Some(json!(3)), "its pc is not text"),
            ("repo", None, "its repo is not text"),
            ("command", Some(json!(null)), "its command is not text"),
            ("taken", Some(json!(17)), "its taken is not text"),
        ] {
            assert_eq!(Claim::of(&with(&claim, key, value.clone())), Err(why.to_owned()), "{key} {value:?}");
        }
        assert_eq!(Claim::of("[]"), Err("it is not a JSON object".to_owned()));
        assert!(Claim::of("{").is_err_and(|why| why.starts_with("it is not JSON")));
    }

    #[test]
    fn a_hold_claim_with_a_field_missing_or_malformed_is_refused() {
        let claim = hold_claim();
        let ceiling = "its ceiling is not a whole number of seconds above 0";
        let pid = "its pid is not a process id above 0";
        for (key, value, why) in [
            ("holder", None, "its holder is not text".to_owned()),
            ("holder", Some(json!("a\nb")), "its holder holds a control character".to_owned()),
            ("holder", Some(json!("")), "its holder is empty".to_owned()),
            ("ceiling", Some(json!(0)), ceiling.to_owned()),
            ("ceiling", Some(json!(-5)), ceiling.to_owned()),
            ("ceiling", Some(json!("60")), ceiling.to_owned()),
            ("ceiling", None, ceiling.to_owned()),
            ("pid", Some(json!(0)), pid.to_owned()),
            ("pid", Some(json!(u64::from(u32::MAX) + 1)), pid.to_owned()),
            ("pid", None, pid.to_owned()),
            ("started", Some(json!(false)), "its started is not text".to_owned()),
        ] {
            assert_eq!(Claim::of(&with(&claim, key, value.clone())), Err(why), "{key} {value:?}");
        }
        assert!(
            Claim::of(&with(&claim, "pid", Some(json!(u32::MAX)))).is_ok(),
            "the highest pid a u32 holds"
        );
    }

    #[test]
    fn a_holder_text_is_refused_empty_with_a_control_character_or_past_the_command_cap() {
        assert_eq!(holder_refusal("github-actions repo ci/test run 7"), None);
        assert_eq!(holder_refusal(&"é".repeat(MOST_COMMAND_CHARS)), None, "the cap counts characters");
        assert_eq!(holder_refusal(""), Some("is empty".to_owned()));
        for control in ["a\nb", "a\rb", "a\u{1b}[2Jb", "a\u{0}b", "a\u{85}b", "tab\there"] {
            assert_eq!(holder_refusal(control), Some("holds a control character".to_owned()), "{control:?}");
        }
        assert_eq!(
            holder_refusal(&"x".repeat(MOST_COMMAND_CHARS + 1)),
            Some(format!("is longer than {MOST_COMMAND_CHARS} characters"))
        );
        assert_eq!(
            holder_line("a\nb", "holds a control character"),
            r"gate box: the holder 'a\nb' holds a control character",
            "the line shows the text escaped"
        );
    }

    fn judged(n: usize, live: bool, session: Option<&str>) -> Judged {
        Judged {
            n,
            live,
            session: session.map(str::to_owned),
        }
    }

    #[test]
    fn a_taker_gets_its_own_live_slot_else_the_lowest_free_else_none() {
        let slots = [
            judged(0, true, None),
            judged(1, false, Some("old")),
            judged(2, true, Some("s1")),
            judged(3, false, None),
        ];
        assert_eq!(chosen(&slots, 4, Some("s1")), Take::Kept(2), "a session keeps the slot it holds");
        assert_eq!(chosen(&slots, 4, Some("s2")), Take::Free(1), "the lowest free slot");
        assert_eq!(chosen(&slots, 4, None), Take::Free(1), "a hold takes the lowest free slot");
        assert_eq!(
            chosen(&slots, 4, Some("old")),
            Take::Free(1),
            "a dead claim of the session is no slot of its own"
        );
        let full = [judged(0, true, Some("a")), judged(1, true, None)];
        assert_eq!(chosen(&full, 2, Some("b")), Take::Full { held: 2 });
        assert_eq!(chosen(&full, 2, Some("a")), Take::Kept(0), "a full builder keeps a session its slot");
        assert_eq!(chosen(&[], 1, None), Take::Free(0), "a slot with no claim is free");
        assert_eq!(chosen(&[judged(4, true, None)], 3, None), Take::Free(0), "a slot not judged is free");
    }

    #[test]
    fn a_live_claim_past_a_lowered_count_counts_against_it() {
        let slots = [judged(0, false, None), judged(2, true, Some("s1")), judged(5, true, None)];
        assert_eq!(chosen(&slots, 2, Some("s2")), Take::Full { held: 2 }, "two live claims fill a count of 2");
        assert_eq!(chosen(&slots, 1, None), Take::Full { held: 2 }, "and overfill a count of 1");
        assert_eq!(chosen(&slots, 2, Some("s1")), Take::Kept(2), "a session keeps its claim past the count");
        assert_eq!(chosen(&slots, 3, Some("s2")), Take::Free(0), "a free slot below the count");
        let high = [judged(0, true, None), judged(1, true, None), judged(4, true, None)];
        assert_eq!(chosen(&high, 4, None), Take::Free(2), "only an index below the count is taken");
    }

    #[test]
    fn the_names_and_lines() {
        assert_eq!(claim_name(3), "3.json");
        assert_eq!(lock_name(3), "3.lock");
        assert_eq!(full_line(2, 2), "gate: remote builder is full: 2 of 2 slots held");
        assert_eq!(waiting_line(1, 1), "gate: waiting for a builder slot: 1 of 1 held");
        assert_eq!(super::ceiling_line(5), "gate: hold ended at its ceiling of 5 s");
    }

    const NOW: &str = "2026-10-27T10:05:00Z";

    fn hold(holder: &str) -> Claim {
        Claim::Hold(HoldClaim {
            holder: holder.to_owned(),
            ceiling: 3600,
            pid: 42,
            started: "2026-10-27T10:00:00Z".to_owned(),
        })
    }

    fn session(command: &str) -> Claim {
        Claim::Session(SessionClaim {
            session: "s1".to_owned(),
            pc: "pc1".to_owned(),
            repo: "repo1".to_owned(),
            command: command.to_owned(),
            taken: "2026-10-27T10:01:00Z".to_owned(),
            kind: SessionKind::Ordinary,
        })
    }

    /// The JSON body of a box slots line.
    fn body(line: &str) -> Value {
        let body = line.strip_prefix(BOX_SLOTS_LINE).expect("the line starts with its prefix");
        serde_json::from_str(body).expect("the body is JSON")
    }

    #[test]
    fn the_box_slots_line_reads_back_with_a_session_and_a_hold() {
        let slots = BoxSlots {
            now: NOW.to_owned(),
            count: Some(2),
            count_problem: None,
            unreadable: 0,
            more: 0,
            holders: vec![
                Holder {
                    slot: 0,
                    claim: session("cargo test"),
                },
                Holder {
                    slot: 1,
                    claim: hold("github-actions repo ci/test run 7"),
                },
            ],
        };
        let line = slots.line();
        assert!(!line.contains('\n'), "{line}");
        assert!(
            line.starts_with(r#"gate: remote box slots {"v":1,"now":"2026-10-27T10:05:00Z","count":2,"holders":["#),
            "{line}"
        );
        assert_eq!(
            body(&line)["holders"],
            json!([
                {
                    "slot": 0,
                    "kind": "session",
                    "session": "s1",
                    "pc": "pc1",
                    "repo": "repo1",
                    "command": "cargo test",
                    "taken": "2026-10-27T10:01:00Z"
                },
                {
                    "slot": 1,
                    "kind": "hold",
                    "holder": "github-actions repo ci/test run 7",
                    "ceiling": 3600,
                    "builderPid": 42,
                    "started": "2026-10-27T10:00:00Z"
                },
            ]),
            "{line}"
        );
        assert_eq!(BoxSlots::of_line(&line), Ok(slots));
    }

    #[test]
    fn a_box_slots_line_with_no_count_says_null_and_why_the_count_file_did_not_read() {
        let none = BoxSlots::looked(NOW, Ok(None), Vec::new());
        assert_eq!(
            none.line(),
            r#"gate: remote box slots {"v":1,"now":"2026-10-27T10:05:00Z","count":null,"holders":[]}"#
        );
        assert_eq!(BoxSlots::of_line(&none.line()), Ok(none));
        let unread = BoxSlots::looked(NOW, Err("its v is not 1".to_owned()), Vec::new());
        assert_eq!(
            unread.line(),
            r#"gate: remote box slots {"v":1,"now":"2026-10-27T10:05:00Z","count":null,"countProblem":"its v is not 1","holders":[]}"#
        );
        assert_eq!(BoxSlots::of_line(&unread.line()), Ok(unread));
    }

    #[test]
    fn a_claim_that_does_not_read_is_counted_unreadable_and_said_only_when_there_is_one() {
        let read = BoxSlots::looked(NOW, Ok(Some(3)), vec![(2, Some(hold("h").text())), (0, Some(session("c").text()))]);
        assert_eq!(read.unreadable, 0);
        assert_eq!(read.holders.iter().map(|holder| holder.slot).collect::<Vec<_>>(), [0, 2]);
        assert!(body(&read.line()).get("unreadable").is_none(), "{}", read.line());
        let unread = BoxSlots::looked(NOW, Ok(Some(3)), vec![(0, None), (1, Some("{".to_owned())), (2, Some(hold("h").text()))]);
        assert_eq!(unread.unreadable, 2);
        assert_eq!(body(&unread.line())["unreadable"], json!(2));
        assert_eq!(BoxSlots::of_line(&unread.line()), Ok(unread));
    }

    #[test]
    fn a_long_command_or_holder_is_cut_to_300_characters_in_the_line() {
        let long = "é".repeat(400);
        let mut held = BoxSlots::looked(NOW, Ok(Some(2)), vec![(0, Some(session(&long).text()))]);
        held.holders.push(Holder { slot: 1, claim: hold(&long) });
        let read = BoxSlots::of_line(&held.line()).expect("the line reads back");
        let texts: Vec<usize> = read
            .holders
            .iter()
            .map(|holder| match &holder.claim {
                Claim::Session(claim) => claim.command.chars().count(),
                Claim::Hold(claim) => claim.holder.chars().count(),
            })
            .collect();
        assert_eq!(texts, [MOST_COMMAND_CHARS, MOST_COMMAND_CHARS]);
    }

    #[test]
    fn a_malformed_box_slots_line_is_refused() {
        let line = |body: &str| format!("{BOX_SLOTS_LINE}{body}");
        let holder = r#"{"slot":0,"kind":"hold","holder":"h","ceiling":5,"builderPid":7,"started":"t"}"#;
        assert!(BoxSlots::of_line(&line(&format!(r#"{{"v":1,"now":"t","count":1,"holders":[{holder}]}}"#))).is_ok());
        for (text, why) in [
            ("gate: remote box slot {}".to_owned(), "it does not start with 'gate: remote box slots '"),
            (line("[]"), "it is not a JSON object"),
            (line(r#"{"v":2,"now":"t","count":1,"holders":[]}"#), "its v is not 1"),
            (line(r#"{"v":1,"count":1,"holders":[]}"#), "its now is not text"),
            (
                line(r#"{"v":1,"now":"t","count":0,"holders":[]}"#),
                "its count is not null or a whole number from 1 to 64",
            ),
            (
                line(r#"{"v":1,"now":"t","holders":[]}"#),
                "its count is not null or a whole number from 1 to 64",
            ),
            (
                line(r#"{"v":1,"now":"t","count":null,"countProblem":3,"holders":[]}"#),
                "its countProblem is not text",
            ),
            (
                line(r#"{"v":1,"now":"t","count":null,"unreadable":-1,"holders":[]}"#),
                "its unreadable is not a whole number",
            ),
            (line(r#"{"v":1,"now":"t","count":1,"holders":{}}"#), "its holders is not a list"),
            (
                line(r#"{"v":1,"now":"t","count":1,"holders":[{"kind":"hold"}]}"#),
                "its holder 0 has no slot number",
            ),
            (
                line(r#"{"v":1,"now":"t","count":1,"holders":[{"slot":0,"kind":"hold","holder":"h","ceiling":5,"pid":7,"started":"t"}]}"#),
                "its holder 0 names a pid, not a builderPid",
            ),
            (
                line(r#"{"v":1,"now":"t","count":1,"holders":[{"slot":0,"kind":"hold","holder":"h","ceiling":5,"started":"t"}]}"#),
                "its holder 0: its builderPid is not a process id above 0",
            ),
            (
                line(r#"{"v":1,"now":"t","count":1,"more":"2","holders":[]}"#),
                "its more is not a whole number",
            ),
            (
                line(r#"{"v":1,"now":"t","count":1,"holders":[{"slot":0,"kind":"other"}]}"#),
                "its holder 0: its kind is not session or hold",
            ),
        ] {
            assert_eq!(BoxSlots::of_line(&text), Err(why.to_owned()), "{text}");
        }
        assert!(BoxSlots::of_line(&line("{")).is_err_and(|why| why.starts_with("it is not JSON")));
    }

    #[test]
    fn a_claim_index_is_read_only_from_the_name_its_claim_is_written_under() {
        assert_eq!(claim_index("0.json"), Some(0));
        assert_eq!(claim_index("12.json"), Some(12));
        for other in [
            "00.json",
            "007.json",
            "0.JSON",
            "0.Json",
            "0.lock",
            ".json",
            "a.json",
            "-1.json",
            "+1.json",
            "0.json.new-7",
            "１.json",
        ] {
            assert_eq!(claim_index(other), None, "{other:?}");
        }
        assert_eq!(claim_index("99999999999999999999999.json"), None, "past a usize");
    }

    #[test]
    fn a_holder_s_pc_and_repo_are_cut_as_a_claim_s_writer_cuts_them() {
        let long = "p".repeat(MOST_NAME_CHARS + 50);
        let claim = Claim::Session(SessionClaim {
            session: "s1".to_owned(),
            pc: long.clone(),
            repo: long,
            command: "c".to_owned(),
            taken: "t".to_owned(),
            kind: SessionKind::Ordinary,
        });
        let slots = BoxSlots::looked(NOW, Ok(Some(1)), vec![(0, Some(claim.text()))]);
        let read = BoxSlots::of_line(&slots.line()).expect("the line reads back");
        let cut: Vec<(usize, usize)> = read
            .holders
            .iter()
            .filter_map(|holder| match &holder.claim {
                Claim::Session(said) => Some((said.pc.chars().count(), said.repo.chars().count())),
                Claim::Hold(_) => None,
            })
            .collect();
        assert_eq!(cut, [(MOST_NAME_CHARS, MOST_NAME_CHARS)]);
    }

    #[test]
    fn a_look_whose_holders_would_pass_the_line_cap_keeps_those_that_fit_and_counts_the_rest_as_more() {
        let heavy = |chars: usize| "\"𝄞".repeat(chars / 2);
        let claims = (0..64)
            .map(|n| {
                let claim = Claim::Session(SessionClaim {
                    session: "s1".to_owned(),
                    pc: heavy(MOST_NAME_CHARS),
                    repo: heavy(MOST_NAME_CHARS),
                    command: heavy(MOST_COMMAND_CHARS),
                    taken: "t".to_owned(),
                    kind: SessionKind::Ordinary,
                });
                (n, Some(claim.text()))
            })
            .collect();
        let slots = BoxSlots::looked(NOW, Ok(Some(MOST_SLOTS)), claims);
        let line = slots.line();
        assert!(line.len() <= MOST_LINE_BYTES, "{} bytes", line.len());
        assert!(slots.more > 0, "some holders are left out");
        assert_eq!(slots.holders.len() + slots.more, 64);
        assert_eq!(body(&line)["more"], json!(slots.more));
        assert_eq!(BoxSlots::of_line(&line), Ok(slots));
    }

    #[test]
    fn a_look_keeps_the_first_64_holders_by_slot_and_counts_the_rest_as_more() {
        let claims = (0..70).rev().map(|n| (n, Some(hold("h").text()))).collect();
        let slots = BoxSlots::looked(NOW, Ok(Some(MOST_SLOTS)), claims);
        assert_eq!(slots.holders.len(), 64);
        assert_eq!(slots.holders.first().map(|holder| holder.slot), Some(0));
        assert_eq!(slots.holders.last().map(|holder| holder.slot), Some(63));
        assert_eq!(slots.more, 6);
        assert_eq!(body(&slots.line())["more"], json!(6));
        assert_eq!(BoxSlots::of_line(&slots.line()), Ok(slots));
        let few = BoxSlots::looked(NOW, Ok(Some(1)), vec![(0, Some(hold("h").text()))]);
        assert!(body(&few.line()).get("more").is_none(), "{}", few.line());
    }

    const TAKEN: &str = "2026-10-27T10:00:00Z";
    const LATER: &str = "2026-10-27T10:02:00Z";

    /// The claim the critical session `id` makes at `taken`, its command as a run call names it.
    fn fresh(id: &str, taken: &str) -> SessionClaim {
        SessionClaim::capped(id, "pc1", "repo1", "bench", taken).critical()
    }

    /// The claim of the critical session `id` that got the builder at `admitted`.
    fn admitted_at(id: &str, admitted: &str) -> SessionClaim {
        SessionClaim {
            kind: SessionKind::Critical {
                admitted: Some(admitted.to_owned()),
            },
            ..fresh(id, TAKEN)
        }
    }

    fn live(n: usize, claim: Claim) -> Live {
        Live { n, claim: Some(claim) }
    }

    /// The live slot 0 of the ordinary session `id`.
    fn ordinary(id: &str) -> Live {
        live(0, Claim::Session(SessionClaim::capped(id, "pc1", "repo1", "cargo test", TAKEN)))
    }

    fn pool(live: &[Live]) -> Pool {
        Pool {
            live: live.to_vec(),
            desktops: 0,
        }
    }

    /// The pool with the critical claim `claim` at its index and `others`.
    fn with_critical(claim: SessionClaim, others: &[Live]) -> Pool {
        pool(&[others, &[live(CRITICAL_SLOT, Claim::Session(claim))]].concat())
    }

    fn going(names: &[&str], at: Option<usize>) -> Decision {
        Decision::Going {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            at,
        }
    }

    #[test]
    fn a_critical_claim_reads_back_with_its_fields_and_an_ordinary_one_has_neither() {
        let waiting = Claim::Session(fresh("c1", TAKEN));
        let has = Claim::Session(admitted_at("c1", LATER));
        for claim in [&waiting, &has] {
            assert_eq!(Claim::of(&claim.text()).as_ref(), Ok(claim));
        }
        assert_eq!(
            waiting.text(),
            r#"{"v":1,"kind":"session","session":"c1","pc":"pc1","repo":"repo1","command":"bench","taken":"2026-10-27T10:00:00Z","critical":true}"#
        );
        assert!(
            has.text().ends_with(r#""critical":true,"admitted":"2026-10-27T10:02:00Z"}"#),
            "{}",
            has.text()
        );
        assert_eq!(
            Claim::Session(SessionClaim::capped("s1", "pc1", "repo1", "cargo test", TAKEN)).text(),
            r#"{"v":1,"kind":"session","session":"s1","pc":"pc1","repo":"repo1","command":"cargo test","taken":"2026-10-27T10:00:00Z"}"#
        );
    }

    #[test]
    fn a_critical_or_admitted_of_the_wrong_form_is_refused() {
        let claim = session_claim();
        assert_eq!(
            Claim::of(&with(&claim, "critical", Some(json!("yes")))),
            Err("its critical is not true or false".to_owned())
        );
        assert_eq!(
            Claim::of(&with(&claim, "critical", Some(json!(false)))).map(|claim| claim.critical().is_some()),
            Ok(false)
        );
        let mut critical = claim;
        critical["critical"] = json!(true);
        for admitted in [json!(null), json!(5)] {
            assert_eq!(
                Claim::of(&with(&critical, "admitted", Some(admitted))),
                Err("its admitted is not text".to_owned())
            );
        }
    }

    #[test]
    fn the_box_slots_line_carries_a_critical_holder_s_fields() {
        let claims = vec![
            (0, Some(session("cargo test").text())),
            (CRITICAL_SLOT, Some(Claim::Session(admitted_at("c1", LATER)).text())),
        ];
        let slots = BoxSlots::looked(NOW, Ok(Some(1)), claims);
        let said = body(&slots.line());
        assert_eq!(said["holders"][1]["slot"], json!(64));
        assert_eq!(said["holders"][1]["critical"], json!(true));
        assert_eq!(said["holders"][1]["admitted"], json!(LATER));
        assert!(said["holders"][0].get("critical").is_none(), "{said}");
        assert_eq!(BoxSlots::of_line(&slots.line()), Ok(slots));
    }

    #[test]
    fn a_critical_claim_is_dead_past_660_s_of_its_admission_or_with_no_time() {
        let now: Timestamp = "2026-10-27T10:11:00Z".parse().expect("a time");
        for (admitted, dead) in [
            ("2026-10-27T10:00:00Z", false),
            ("2026-10-27T09:59:59Z", true),
            ("2026-10-27T10:22:00Z", false),
            ("2026-10-27T10:22:01Z", true),
            ("soon", true),
            ("", true),
        ] {
            assert_eq!(critical_dead(&admitted_at("c1", admitted), now), dead, "{admitted:?}");
        }
        assert!(!critical_dead(&fresh("c1", "2020-01-01T00:00:00Z"), now), "one that waits has no age");
    }

    #[test]
    fn what_is_left_of_the_limit_counts_from_the_admission() {
        let left = |admitted: &str, now: &str| critical_left(admitted, now.parse().expect("a time"), CRITICAL_LIMIT);
        assert_eq!(left(TAKEN, TAKEN), CRITICAL_LIMIT);
        assert_eq!(left(TAKEN, LATER), Duration::from_secs(480));
        assert_eq!(left(TAKEN, "2026-10-27T10:10:00Z"), Duration::ZERO);
        assert_eq!(left(TAKEN, "2026-10-27T11:00:00Z"), Duration::ZERO);
        assert_eq!(left(LATER, TAKEN), CRITICAL_LIMIT, "a time to come gives no more than the limit");
        assert_eq!(left("soon", TAKEN), Duration::ZERO);
    }

    #[test]
    fn a_critical_session_with_no_claim_and_nothing_going_gets_the_builder_stamped_now() {
        let fresh = fresh("c1", LATER);
        let expected = Decision::Admitted {
            claim: SessionClaim {
                taken: LATER.to_owned(),
                ..admitted_at("c1", LATER)
            },
            at: Some(CRITICAL_SLOT),
        };
        assert_eq!(decided(Asker::Critical(&fresh), &pool(&[]), Some(2)), expected);
        assert_eq!(
            decided(Asker::Critical(&fresh), &pool(&[ordinary("c1")]), Some(2)),
            expected,
            "an ordinary claim of its own is no other work"
        );
    }

    #[test]
    fn a_critical_session_with_no_claim_and_work_going_waits_with_an_unstamped_claim() {
        let asked = fresh("c1", LATER);
        let slots = [ordinary("s1"), live(1, hold("ci run 7")), Live { n: 2, claim: None }];
        assert_eq!(
            decided(Asker::Critical(&asked), &pool(&slots), Some(3)),
            going(
                &["repo1: cargo test", "ci run 7", "a hold whose claim does not read"],
                Some(CRITICAL_SLOT)
            )
        );
        let at_64 = Live {
            n: CRITICAL_SLOT,
            ..ordinary("s1")
        };
        assert_eq!(
            decided(Asker::Critical(&asked), &pool(&[at_64]), Some(3)),
            going(&["repo1: cargo test"], None),
            "another's ordinary claim at the critical index is never written over"
        );
    }

    #[test]
    fn a_critical_session_that_finds_a_desktop_hold_waits_with_no_claim() {
        let asked = fresh("c1", LATER);
        let desktop = Pool {
            desktops: 1,
            ..pool(&[ordinary("s1")])
        };
        assert_eq!(
            decided(Asker::Critical(&asked), &desktop, Some(3)),
            going(&["repo1: cargo test", "the desktop, held by an agent"], None)
        );
    }

    #[test]
    fn a_critical_session_s_own_claim_keeps_its_first_stamp_and_gets_one_when_it_had_none() {
        let asked = fresh("c1", LATER);
        let stamped = admitted_at("c1", TAKEN);
        assert_eq!(
            decided(Asker::Critical(&asked), &with_critical(stamped.clone(), &[]), Some(2)),
            Decision::Admitted { claim: stamped, at: None }
        );
        let elsewhere = pool(&[live(3, Claim::Session(fresh("c1", TAKEN)))]);
        assert_eq!(
            decided(Asker::Critical(&asked), &elsewhere, Some(2)),
            Decision::Admitted {
                claim: admitted_at("c1", LATER),
                at: Some(3)
            },
            "a claim is critical by its text, whatever its index"
        );
    }

    #[test]
    fn a_critical_session_s_claim_takes_the_command_its_run_call_names() {
        let nameless = SessionClaim {
            command: String::new(),
            ..admitted_at("c1", TAKEN)
        };
        assert_eq!(
            decided(Asker::Critical(&fresh("c1", LATER)), &with_critical(nameless, &[]), Some(2)),
            Decision::Admitted {
                claim: admitted_at("c1", TAKEN),
                at: Some(CRITICAL_SLOT)
            }
        );
    }

    #[test]
    fn a_critical_session_with_its_own_claim_and_work_going_waits_and_leaves_its_claim() {
        let asked = fresh("c1", LATER);
        for own in [fresh("c1", TAKEN), admitted_at("c1", TAKEN)] {
            assert_eq!(
                decided(Asker::Critical(&asked), &with_critical(own, &[ordinary("s1")]), Some(2)),
                going(&["repo1: cargo test"], None)
            );
        }
    }

    #[test]
    fn a_critical_session_behind_another_s_critical_claim_is_refused_critical() {
        let asked = fresh("c1", LATER);
        let other = admitted_at("c2", TAKEN);
        for others in [vec![], vec![ordinary("s1")]] {
            assert_eq!(
                decided(Asker::Critical(&asked), &with_critical(other.clone(), &others), Some(2)),
                Decision::Critical(other.clone())
            );
        }
    }

    #[test]
    fn a_critical_session_on_a_builder_with_no_count_is_refused_uncounted_whatever_stands() {
        let asked = fresh("c1", LATER);
        for pool in [
            pool(&[]),
            pool(&[ordinary("s1")]),
            with_critical(admitted_at("c1", TAKEN), &[]),
            with_critical(admitted_at("c2", TAKEN), &[]),
        ] {
            assert_eq!(decided(Asker::Critical(&asked), &pool, None), Decision::Uncounted, "{pool:?}");
        }
    }

    #[test]
    fn an_ordinary_session_with_a_live_claim_passes_beside_another_s_critical_claim() {
        let pool = with_critical(fresh("c1", TAKEN), &[ordinary("s1")]);
        for count in [Some(1), None] {
            assert_eq!(decided(Asker::Session("s1"), &pool, count), Decision::Kept(0));
        }
    }

    #[test]
    fn an_ordinary_session_with_no_claim_is_refused_critical_with_or_without_a_count() {
        for claim in [fresh("c1", TAKEN), admitted_at("c1", TAKEN)] {
            for count in [Some(4), None] {
                assert_eq!(
                    decided(Asker::Session("s1"), &with_critical(claim.clone(), &[]), count),
                    Decision::Critical(claim.clone())
                );
            }
        }
    }

    #[test]
    fn with_no_critical_claim_an_ordinary_session_and_a_hold_get_what_the_count_gives() {
        let slots = pool(&[ordinary("s1")]);
        for asker in [Asker::Session("s2"), Asker::Hold] {
            assert_eq!(decided(asker, &slots, Some(2)), Decision::Free(1));
            assert_eq!(decided(asker, &slots, Some(1)), Decision::Full { held: 1, count: 1 });
            assert_eq!(decided(asker, &slots, None), Decision::Unneeded);
        }
        let desktop = Pool { desktops: 1, ..slots };
        assert_eq!(decided(Asker::Hold, &desktop, Some(2)), Decision::Free(1), "a desktop hold takes no slot");
        let past = pool(&[Live {
            n: CRITICAL_SLOT,
            ..ordinary("s1")
        }]);
        assert_eq!(
            decided(Asker::Session("s2"), &past, Some(1)),
            Decision::Full { held: 1, count: 1 },
            "an ordinary claim at the critical index is an ordinary one"
        );
    }

    #[test]
    fn a_hold_behind_a_critical_claim_is_refused_critical() {
        let claim = fresh("c1", TAKEN);
        assert_eq!(
            decided(Asker::Hold, &with_critical(claim.clone(), &[]), Some(4)),
            Decision::Critical(claim)
        );
    }

    #[test]
    fn a_desktop_hold_waits_for_the_critical_claim_that_stands() {
        let claim = admitted_at("c1", TAKEN);
        assert_eq!(with_critical(claim.clone(), &[ordinary("s1")]).critical(), Some(&claim));
        assert_eq!(pool(&[ordinary("s1"), live(1, hold("h"))]).critical(), None);
    }

    #[test]
    fn the_critical_lines() {
        let claim = admitted_at("c1", LATER);
        assert_eq!(
            critical_line(&claim),
            "gate: remote builder is held for a measuring run of repo1 since 2026-10-27T10:00:00Z: bench"
        );
        let nameless = SessionClaim {
            command: String::new(),
            ..claim.clone()
        };
        assert_eq!(
            critical_line(&nameless),
            "gate: remote builder is held for a measuring run of repo1 since 2026-10-27T10:00:00Z"
        );
        assert_eq!(UNCOUNTED_LINE, "gate: a critical run needs the builder's slot count; run gate push");
        assert_eq!(
            hold_behind_line(&claim),
            "gate: waiting for a builder slot: held for a measuring run of repo1"
        );
        assert_eq!(
            desktop_behind_line(&claim),
            "gate: desktop hold: waiting for a measuring run of repo1 to end"
        );
        assert_eq!(limit_ended_line(), "gate: a critical run may hold a builder for 600 s; ended");
        assert_eq!(
            limit_passed_line(),
            "gate: a critical run may hold a builder for 600 s; they passed before the command started"
        );
    }

    #[test]
    fn an_ordinary_claim_with_no_command_is_given_its_session_s_recorded_one() {
        let bare = |id| live(0, Claim::Session(SessionClaim::capped(id, "pc1", "repo1", "", TAKEN)));
        let recorded = |id: &str| Ok(if id == "s1" { "cargo build".to_owned() } else { String::new() });
        let asked = fresh("c1", LATER);
        for (own, name) in [
            (bare("s1"), "repo1: cargo build"),
            (bare("s2"), "repo1"),
            (ordinary("s1"), "repo1: cargo test"),
        ] {
            let pool = with_critical(fresh("c1", TAKEN), &[own])
                .with_commands(recorded)
                .expect("the records read");
            assert_eq!(decided(Asker::Critical(&asked), &pool, Some(2)), going(&[name], None));
        }
        let own = SessionClaim {
            command: String::new(),
            ..fresh("c1", TAKEN)
        };
        let critical = with_critical(own, &[]);
        assert_eq!(
            critical.clone().with_commands(|_| Err("read".to_owned())),
            Ok(critical),
            "a critical claim takes its command from its own call"
        );
        assert_eq!(
            pool(&[bare("s1")]).with_commands(|_| Err("why".to_owned())),
            Err("why".to_owned()),
            "a record that cannot be read is said"
        );
    }

    #[test]
    fn a_critical_command_ends_at_the_earlier_of_its_timeout_and_its_hold_s_end() {
        let left = Duration::from_millis(90_500);
        let at = |timeout| {
            let wall = Wall::of(timeout, left);
            (wall.limit, wall.of_hold, wall.seconds())
        };
        assert_eq!(at(Some(90)), (Duration::from_secs(90), false, 90));
        assert_eq!(at(Some(91)), (left, true, 91));
        assert_eq!(at(None), (left, true, 91));
        let even = Wall::of(Some(60), Duration::from_mins(1));
        assert!(!even.of_hold, "a timeout reached with the hold is the timeout's");
    }

    #[test]
    fn a_critical_run_s_kill_line_names_wall_time_alone() {
        let wall = Wall::of(Some(90), Duration::from_mins(10));
        let ran = Duration::from_millis(90_400);
        assert_eq!(
            wall.kill_line(ran, 88.0, "cargo bench", "builder"),
            "gate: TIMED OUT on builder after 90 s (wall 90 s, machine free 88% on average); killed cargo bench and its children"
        );
        assert_eq!(
            wall.kill_line(ran, 12.5, "cargo bench", ""),
            "gate: TIMED OUT after 90 s (wall 90 s, machine free 12.5% on average); killed cargo bench and its children"
        );
    }

    #[test]
    fn the_going_line_names_at_most_five() {
        let names: Vec<String> = (1..=7).map(|n| format!("r{n}: c")).collect();
        assert_eq!(going_line(&names[..1]), "gate: waiting for the builder to empty: 1 still going: r1: c");
        assert_eq!(
            going_line(&names[..5]),
            "gate: waiting for the builder to empty: 5 still going: r1: c; r2: c; r3: c; r4: c; r5: c"
        );
        assert_eq!(
            going_line(&names),
            "gate: waiting for the builder to empty: 7 still going: r1: c; r2: c; r3: c; r4: c; r5: c and 2 more"
        );
    }

    #[test]
    fn a_claim_s_texts_are_cut_and_escaped_in_the_critical_lines() {
        let claim = SessionClaim {
            repo: format!("\u{1b}{}", "r".repeat(MOST_NAME_CHARS)),
            command: format!("\u{1b}{}", "c".repeat(MOST_COMMAND_CHARS)),
            ..fresh("c1", TAKEN)
        };
        let (repo, command) = ("r".repeat(MOST_NAME_CHARS - 1), "c".repeat(MOST_COMMAND_CHARS - 1));
        assert_eq!(
            critical_line(&claim),
            format!(r"gate: remote builder is held for a measuring run of \u{{1b}}{repo} since {TAKEN}: \u{{1b}}{command}")
        );
        let ordinary = SessionClaim {
            kind: SessionKind::Ordinary,
            ..claim
        };
        let slots = pool(&[live(0, Claim::Session(ordinary))]);
        let name = format!(r"\u{{1b}}{repo}: \u{{1b}}{command}");
        assert_eq!(decided(Asker::Critical(&fresh("c1", LATER)), &pool(&[]), None), Decision::Uncounted);
        assert_eq!(
            decided(Asker::Critical(&fresh("c2", LATER)), &slots, Some(1)),
            going(&[&name], Some(CRITICAL_SLOT))
        );
    }
}
