//! Identifier forms (data.md section 2), cursors and `since` (wire.md section 6), ULIDs.
//!
//! [`Ms`], [`Cursor`] and [`Since`] are re-exported at the crate root.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::values::ParseError;

/// Unix milliseconds, UTC (data.md R4).
pub type Ms = i64;

fn is_hex8(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A machine id: 8 lowercase hex characters.
pub fn machine_id(s: &str) -> Result<(), ParseError> {
    if is_hex8(s) {
        Ok(())
    } else {
        Err(ParseError::new("machine id", s))
    }
}

/// A database epoch: 8 lowercase hex characters.
pub fn epoch(s: &str) -> Result<(), ParseError> {
    if is_hex8(s) {
        Ok(())
    } else {
        Err(ParseError::new("db epoch", s))
    }
}

/// A plan id: `[a-z0-9][a-z0-9-]{0,39}`.
pub fn plan_id(s: &str) -> Result<(), ParseError> {
    let b = s.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 40
        && matches!(b[0], b'a'..=b'z' | b'0'..=b'9')
        && b.iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("plan id", s))
    }
}

/// A lane name (profile.md section 3, "Lanes"): `[a-z0-9][a-z0-9-]{0,31}`.
pub fn lane_name(s: &str) -> Result<(), ParseError> {
    let b = s.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 32
        && matches!(b[0], b'a'..=b'z' | b'0'..=b'9')
        && b.iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("lane name", s))
    }
}

/// An item key: `[A-Za-z0-9][A-Za-z0-9._-]{0,31}`.
pub fn item_key(s: &str) -> Result<(), ParseError> {
    let b = s.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("item key", s))
    }
}

/// An item id `<plan id>/<key>`; returns the two parts.
pub fn item_id(s: &str) -> Result<(&str, &str), ParseError> {
    let (plan, key) = s
        .split_once('/')
        .ok_or_else(|| ParseError::new("item id", s))?;
    plan_id(plan).map_err(|_| ParseError::new("item id", s))?;
    item_key(key).map_err(|_| ParseError::new("item id", s))?;
    Ok((plan, key))
}

/// A session id: `s_` + 26-character ULID (Crockford base 32, either case).
pub fn session_id(s: &str) -> Result<(), ParseError> {
    let ok = s.len() == 28
        && s.starts_with("s_")
        && s[2..]
            .bytes()
            .all(|c| CROCKFORD.contains(&c.to_ascii_uppercase()));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("session id", s))
    }
}

/// A command id: 8 to 64 characters of `[A-Za-z0-9_.-]`.
pub fn command_id(s: &str) -> Result<(), ParseError> {
    let ok = (8..=64).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("command id", s))
    }
}

/// A harness (manifest) id: `[a-z0-9-]+`, at most 64 characters (harness.md section 2).
pub fn harness_id(s: &str) -> Result<(), ParseError> {
    let ok = !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("harness id", s))
    }
}

/// An agent name as herd gives one to herdr: `[a-z][a-z0-9_-]{0,31}` (the alphabet of
/// `harness::agent_name`, and of the names v1 gave its agents).
pub fn agent_name(s: &str) -> Result<(), ParseError> {
    let b = s.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("agent name", s))
    }
}

/// A model name: `[A-Za-z0-9._:/-]{1,64}`, not starting with `-` (harness.md section 2).
pub fn model(s: &str) -> Result<(), ParseError> {
    let ok = (1..=64).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'/' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("model", s))
    }
}

/// The shape of a repository name, `owner/name` (profile.md section 5). Whether the owner is
/// in `[forge].owners` is the profile's check, not this one.
pub fn repo(s: &str) -> Result<(), ParseError> {
    let part = |p: &str| {
        (1..=100).contains(&p.len())
            && !p.starts_with(['-', '.'])
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    };
    match s.split_once('/') {
        Some((owner, name)) if part(owner) && part(name) && name != ".." => Ok(()),
        _ => Err(ParseError::new("repo", s)),
    }
}

/// A branch name: `[A-Za-z0-9._/-]{1,100}`, no `..`, no leading `-` or `/` (profile.md
/// section 5).
pub fn branch(s: &str) -> Result<(), ParseError> {
    let ok = (1..=100).contains(&s.len())
        && !s.starts_with(['-', '/'])
        && !s.contains("..")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'/' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ParseError::new("branch", s))
    }
}

/// Crockford base 32, the ULID alphabet.
pub const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A ULID from a time and 10 random bytes: 26 characters that sort by time.
pub fn ulid(now_ms: Ms, random: [u8; 10]) -> String {
    let mut n: u128 = ((now_ms.max(0) as u128) & 0xFFFF_FFFF_FFFF) << 80;
    for (i, b) in random.iter().enumerate() {
        n |= (*b as u128) << (8 * (9 - i));
    }
    let mut out = String::with_capacity(26);
    for i in 0..26 {
        let shift = 5 * (25 - i);
        out.push(CROCKFORD[((n >> shift) & 31) as usize] as char);
    }
    out
}

/// A command id as the CLI makes it: `c_` + ULID.
pub fn new_command_id(now_ms: Ms, random: [u8; 10]) -> String {
    format!("c_{}", ulid(now_ms, random))
}

/// A session id as herd makes it: `s_` + ULID.
pub fn new_session_id(now_ms: Ms, random: [u8; 10]) -> String {
    format!("s_{}", ulid(now_ms, random))
}

/// 8 lowercase hex characters from 4 random bytes (machine ids, epochs).
pub fn hex8(random: [u8; 4]) -> String {
    random.iter().map(|b| format!("{b:02x}")).collect()
}

/// `<epoch>:<seq>`: the only way to address a position in the event log.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cursor {
    /// The db epoch, 8 lowercase hex characters.
    pub epoch: String,
    /// The event sequence number, `0` on an empty log.
    pub seq: i64,
}

impl Cursor {
    /// A cursor from its parts. Not validated.
    pub fn new(epoch: impl Into<String>, seq: i64) -> Cursor {
        Cursor {
            epoch: epoch.into(),
            seq,
        }
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.epoch, self.seq)
    }
}

impl FromStr for Cursor {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Cursor, ParseError> {
        let bad = || ParseError::new("cursor", s);
        let (epoch, seq) = s.split_once(':').ok_or_else(bad)?;
        if !is_hex8(epoch) || seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let seq: i64 = seq.parse().map_err(|_| bad())?;
        Ok(Cursor {
            epoch: epoch.to_string(),
            seq,
        })
    }
}

impl Serialize for Cursor {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Cursor {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<str>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Where a read of events starts (wire.md section 6: `since`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Since {
    /// `"0"`: the oldest event kept. Never a gap.
    Zero,
    /// `"head"`: nothing is returned, only the newest cursor.
    Head,
    /// After this cursor.
    Cursor(Cursor),
}

impl fmt::Display for Since {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Since::Zero => f.write_str("0"),
            Since::Head => f.write_str("head"),
            Since::Cursor(c) => c.fmt(f),
        }
    }
}

impl FromStr for Since {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Since, ParseError> {
        match s {
            "0" => Ok(Since::Zero),
            "head" => Ok(Since::Head),
            other => other.parse().map(Since::Cursor),
        }
    }
}

impl Serialize for Since {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Since {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<str>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}
