//! a replay folder as one file: "MERCSRPL", a version, then packed: each file's name and bytes
//!
//! Only a replay's own files go in and come out, so a file from someone else can't put anything anywhere else, and the
//! sizes are capped while unpacking.

use std::io::{Read, Write};
use std::path::Path;

use serde::Deserialize;

use crate::Run;

const MAGIC: &[u8; 8] = b"MERCSRPL";
const VERSION: u32 = 1;
const MOST_FILES: usize = 5000;
const MOST_BYTES: u64 = 96 << 20;

/// the replay's meta.toml: the run as the player's game saw it end
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Claim {
    pub character: String,
    pub mission: u32,
    pub stage: Option<u32>,
    pub score: u32,
    pub seconds: f32,
    pub routed: u32,
    pub max_combo: u32,
    pub weapon_set: u32,
    pub skills: Vec<(i8, u32)>,
    pub setup: Vec<String>,
    pub rules: u32,
}

impl Claim {
    pub fn run(self) -> Run {
        let character = crate::client::without_costume(&self.character).to_owned();
        Run {
            mission: self.mission,
            stage: self.stage,
            costume: character != self.character,
            character,
            score: self.score,
            seconds: self.seconds,
            routed: self.routed,
            max_combo: self.max_combo,
            weapon_set: self.weapon_set,
            skills: self.skills,
            setup: self.setup,
        }
    }
}

pub fn is_replay_file(name: &str) -> bool {
    let settings = name.strip_prefix("settings-").and_then(|rest| rest.strip_suffix(".toml"));
    matches!(name, "start.lean" | "inputs.txt" | "checks.txt" | "meta.toml") || settings.is_some_and(|frame| !frame.is_empty() && frame.len() <= 9 && frame.bytes().all(|byte| byte.is_ascii_digit()))
}

/// the folder's replay in one file. the player's own title and note stay out
pub fn pack(dir: &Path) -> Result<Vec<u8>, String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).map_err(|error| error.to_string())?.flatten().filter_map(|file| file.file_name().into_string().ok()).filter(|name| is_replay_file(name)).collect();
    names.sort();
    for needed in ["start.lean", "inputs.txt", "meta.toml"] {
        if !names.iter().any(|name| name == needed) {
            return Err(format!("the replay has no {needed}"));
        }
    }
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&VERSION.to_le_bytes());
    let mut packer = flate2::write::ZlibEncoder::new(out, flate2::Compression::default());
    for name in names {
        let mut bytes = std::fs::read(dir.join(&name)).map_err(|error| format!("{name}: {error}"))?;
        if name == "meta.toml" {
            let mut meta: toml::Table = toml::from_str(&String::from_utf8_lossy(&bytes)).map_err(|error| format!("meta.toml: {error}"))?;
            meta.remove("name");
            meta.remove("note");
            bytes = toml::to_string(&meta).map_err(|error| error.to_string())?.into_bytes();
        }
        packer.write_all(&(name.len() as u16).to_le_bytes()).and_then(|()| packer.write_all(name.as_bytes())).and_then(|()| packer.write_all(&(bytes.len() as u64).to_le_bytes())).and_then(|()| packer.write_all(&bytes)).map_err(|error| error.to_string())?;
    }
    packer.finish().map_err(|error| error.to_string())
}

/// the files in a packed replay
pub fn files(packed: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let rest = packed.strip_prefix(MAGIC.as_slice()).ok_or("it is not a replay")?;
    let (version, rest) = rest.split_first_chunk::<4>().ok_or("it is not a replay")?;
    if u32::from_le_bytes(*version) != VERSION {
        return Err("it is a replay of another version".into());
    }
    let damaged = |_| "the replay is damaged".to_owned();
    let mut unpacker = flate2::read::ZlibDecoder::new(rest).take(MOST_BYTES);
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    loop {
        let mut length = [0u8; 2];
        if unpacker.read(&mut length[..1]).map_err(damaged)? == 0 {
            break;
        }
        unpacker.read_exact(&mut length[1..]).map_err(damaged)?;
        let mut name = vec![0u8; usize::from(u16::from_le_bytes(length)).min(64)];
        unpacker.read_exact(&mut name).map_err(damaged)?;
        let name = String::from_utf8(name).map_err(|_| "the replay is damaged")?;
        if !is_replay_file(&name) || files.iter().any(|(other, _)| *other == name) || files.len() >= MOST_FILES {
            return Err("the replay holds files that aren't a replay's".into());
        }
        let mut size = [0u8; 8];
        unpacker.read_exact(&mut size).map_err(damaged)?;
        let size = u64::from_le_bytes(size);
        let mut bytes = Vec::new();
        (&mut unpacker).take(size).read_to_end(&mut bytes).map_err(damaged)?;
        if bytes.len() as u64 != size {
            return Err("the replay is damaged or too big".into());
        }
        files.push((name, bytes));
    }
    Ok(files)
}

pub fn unpack(packed: &[u8], dir: &Path) -> Result<(), String> {
    let files = files(packed)?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    for (name, bytes) in files {
        std::fs::write(dir.join(&name), bytes).map_err(|error| format!("{name}: {error}"))?;
    }
    Ok(())
}

/// what the replay says of itself, and its checks.txt
pub fn claim(packed: &[u8]) -> Result<(Claim, String), String> {
    let files = files(packed)?;
    let text = |needed: &str| files.iter().find(|(name, _)| name == needed).map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned()).ok_or_else(|| format!("the replay has no {needed}"));
    text("start.lean")?;
    text("inputs.txt")?;
    let claim: Claim = toml::from_str(&text("meta.toml")?).map_err(|error| format!("meta.toml: {error}"))?;
    if claim.character.is_empty() || claim.character.len() > 40 || !claim.seconds.is_finite() || claim.skills.len() > 3 || claim.setup.len() > 12 || claim.setup.iter().any(|word| word.len() > 40) {
        return Err("the replay's meta.toml isn't the game's".into());
    }
    Ok((claim, text("checks.txt")?))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// a made up replay folder
    pub fn folder(name: &str, character: &str, score: u32, seconds: f32) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mercs-pack-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 1000 points a second
        let checks: String = (1..=score / 1000).map(|n| format!("{}: {n}.0 {n}.0 {} 0.0 0.0 0.0 0\n", n * 60, n * 1000)).chain([format!("end: - {score} 0\n")]).collect();
        for (file, text) in [("start.lean", "start"), ("inputs.txt", "0"), ("checks.txt", checks.as_str()), ("settings-0.toml", "sixty = true"), ("secret.txt", "mine")] {
            std::fs::write(dir.join(file), text).unwrap();
        }
        std::fs::write(dir.join("meta.toml"), format!("name = \"my run\"\nnote = \"private\"\ncharacter = \"{character}\"\nmission = 768\nscore = {score}\nseconds = {seconds:?}\nrouted = 7\nskills = [[24, 2], [-1, 0]]\nrules = 2\n")).unwrap();
        dir
    }

    #[test]
    fn only_a_replays_files_travel() {
        let dir = folder("travel", "RebeccaCos2", 2020, 100.5);
        let packed = pack(&dir).unwrap();
        let back = dir.with_extension("back");
        unpack(&packed, &back).unwrap();
        assert!(!back.join("secret.txt").exists());
        assert!(!std::fs::read_to_string(back.join("meta.toml")).unwrap().contains("private"));
        let run = claim(&packed).unwrap().0.run();
        assert_eq!(run, Run { character: "Rebecca".into(), costume: true, mission: 768, score: 2020, seconds: 100.5, routed: 7, skills: vec![(24, 2), (-1, 0)], ..Default::default() });
        for dir in [dir, back] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn names_leading_out_are_refused() {
        for name in ["../start.lean", "settings-.toml", "settings-1/..toml", "a.exe", "settings-12a.toml"] {
            assert!(!is_replay_file(name), "{name}");
        }
        let mut packer = flate2::write::ZlibEncoder::new([MAGIC.as_slice(), &VERSION.to_le_bytes()].concat(), Default::default());
        packer.write_all(&[7, 0]).unwrap();
        packer.write_all(b"../evil\x01\0\0\0\0\0\0\0x").unwrap();
        assert!(files(&packer.finish().unwrap()).is_err());
    }
}
