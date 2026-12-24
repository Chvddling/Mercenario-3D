//! what the game, the server and the checker share: the words of the API and the file a replay travels in
//!
//! The rules (docs/leaderboard.md): the numbers of a run come from the checker playing its replay, never from the
//! player. A player has one entry per mission and character, the best one; costumes and loadouts are no other entry.

pub mod client;
pub mod pack;
#[cfg(feature = "server")]
pub mod server;

use serde::{Deserialize, Serialize};

pub const API: u32 = 1;

/// how matches play out: goes up when a change to the game's patches or the controls makes older replays play another
/// way. a server says which it takes
pub const RULES: u32 = 1;

/// the most a replay may take, packed
pub const MAX_REPLAY: usize = 12 << 20;

/// a run as the checker saw it
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// ((level - 1) << 8) | (number - 1), level 6 is EX
    pub mission: u32,
    pub stage: Option<u32>,
    /// Chris, Jill... w/o the costume
    pub character: String,
    pub costume: bool,
    pub score: u32,
    /// the match's own clock
    pub seconds: f32,
    pub routed: u32,
    pub max_combo: u32,
    /// shown only
    #[serde(default)]
    pub weapon_set: u32,
    /// shown only: each a skill's number (-1 none) and level, from 0
    #[serde(default)]
    pub skills: Vec<(i8, u32)>,
    /// shown only: type B, mouse and keyboard...
    #[serde(default)]
    pub setup: Vec<String>,
}

/// what a check came to, a line the game prints and the checker hands the server
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Valid { run: Run },
    Rejected { reason: String },
    /// it couldn't be checked, which says nothing of the run
    Failed { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// waits for the checker
    Pending,
    /// on the board
    Valid,
    /// was valid, the player has a better one since
    Beaten,
    Rejected,
    /// not kept: the player's entry is as good or better already
    NotBetter,
    /// the host took it down
    Removed,
}

impl Status {
    pub fn word(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Valid => "valid",
            Status::Beaten => "beaten",
            Status::Rejected => "rejected",
            Status::NotBetter => "not_better",
            Status::Removed => "removed",
        }
    }

    pub fn of(word: &str) -> Option<Status> {
        [Status::Pending, Status::Valid, Status::Beaten, Status::Rejected, Status::NotBetter, Status::Removed].into_iter().find(|status| status.word() == word)
    }
}

/// GET /api/v1/info
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub name: String,
    pub api: u32,
    /// the RULES it takes runs of
    pub rules: Vec<u32>,
}

/// PUT /api/v1/me
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Player {
    pub name: String,
}

/// the answer to an upload, and GET /api/v1/runs/{id}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunStatus {
    /// empty when it wasn't kept
    pub id: String,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
}

/// a line of a board
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub rank: u32,
    pub id: String,
    pub player: String,
    /// seconds since 1970
    pub uploaded: i64,
    #[serde(flatten)]
    pub run: Run,
}

/// GET /api/v1/boards/{mission}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Board {
    pub mission: u32,
    pub entries: Vec<Entry>,
}

/// POST /api/v1/check/next: the replay to check, at /api/v1/runs/{id}/replay
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
}

/// anything that went wrong
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    pub error: String,
}

/// "Mission 3-2", "Mission EX-4"
pub fn mission_label(id: u32) -> String {
    let (level, number) = ((id >> 8) & 0xFF, (id & 0xFF) + 1);
    if level >= 5 { format!("Mission EX-{number}") } else { format!("Mission {}-{number}", level + 1) }
}

const SKILLS: [&str; 30] = [
    "Medic", "Toughness", "Luck", "Handgun Technique", "Handgun Custom", "Shotgun Technique", "Shotgun Custom",
    "Machine Gun Technique", "Machine Gun Custom", "Rifle Technique", "Magnum Technique", "Bomber", "Combat",
    "Smart Reload", "Technician", "Full Burst", "Weapon Master", "Reversal", "Revenge", "Giant Killing", "Adrenaline",
    "Extension", "Lucky 7", "Close Range", "Old School", "Landing", "Maximizer", "Friendship", "Thunderbolt", "Infinity 7",
];

/// a skill as the game names it, none for an empty place
pub fn skill_name(number: i8) -> Option<&'static str> {
    SKILLS.get(usize::try_from(number).ok()?).copied()
}

/// 32 random bytes in hex
pub fn random_key() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the system gives random numbers");
    hex(&bytes)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn sha256(text: &str) -> String {
    use sha2::Digest;
    hex(&sha2::Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(mission_label(0x300), "Mission 4-1");
        assert_eq!(mission_label(0x501), "Mission EX-2");
        assert_eq!((skill_name(24), skill_name(-1), skill_name(30)), (Some("Old School"), None, None));
    }

    #[test]
    fn outcomes_read_as_written() {
        let outcome = Outcome::Valid { run: Run { character: "Rebecca".into(), score: 2020, skills: vec![(24, 2)], ..Default::default() } };
        let text = serde_json::to_string(&outcome).unwrap();
        assert!(text.starts_with(r#"{"outcome":"valid","run":{"#), "{text}");
        assert_eq!(serde_json::from_str::<Outcome>(&text).unwrap(), outcome);
    }
}
