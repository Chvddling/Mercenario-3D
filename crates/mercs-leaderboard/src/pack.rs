//! a replay folder as one file: "MERCSRPL", a version, then packed: each file's name and bytes
//!
//! Only a replay's own files go in and come out, so a file from someone else can't put anything anywhere else, and the
//! sizes are capped while unpacking.

use std::io::{Read, Write};
use std::path::Path;

use serde::Deserialize;

const MAGIC: &[u8; 8] = b"MERCSRPL";
const VERSION: u32 = 1;
const MOST_FILES: usize = 5000;
const MOST_BYTES: u64 = 96 << 20;

/// what the player says of the run: which board it's for, and to spare the checker a run that wouldn't count anyway
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Claim {
    pub character: String,
    pub mission: u32,
    pub score: u32,
    pub seconds: f32,
    pub frames: u64,
    pub rules: u32,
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

pub fn claim(packed: &[u8]) -> Result<Claim, String> {
    let files = files(packed)?;
    for needed in ["start.lean", "inputs.txt", "checks.txt"] {
        if !files.iter().any(|(name, _)| name == needed) {
            return Err(format!("the replay has no {needed}"));
        }
    }
    let (_, meta) = files.iter().find(|(name, _)| name == "meta.toml").ok_or("the replay has no meta.toml")?;
    let mut claim: Claim = toml::from_str(&String::from_utf8_lossy(meta)).map_err(|error| format!("meta.toml: {error}"))?;
    claim.character = crate::client::without_costume(&claim.character).to_owned();
    Ok(claim)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// a made up replay folder
    pub fn folder(name: &str, character: &str, score: u32) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mercs-pack-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in [("start.lean", "start"), ("inputs.txt", "0"), ("checks.txt", ""), ("settings-0.toml", "sixty = true"), ("secret.txt", "mine")] {
            std::fs::write(dir.join(file), text).unwrap();
        }
        std::fs::write(dir.join("meta.toml"), format!("name = \"my run\"\nnote = \"private\"\ncharacter = \"{character}\"\nmission = 768\nscore = {score}\nseconds = 100.5\nframes = 1\nrules = 1\n")).unwrap();
        dir
    }

    #[test]
    fn only_a_replays_files_travel() {
        let dir = folder("travel", "RebeccaCos2", 2020);
        let packed = pack(&dir).unwrap();
        let back = dir.with_extension("back");
        unpack(&packed, &back).unwrap();
        assert!(!back.join("secret.txt").exists());
        assert!(!std::fs::read_to_string(back.join("meta.toml")).unwrap().contains("private"));
        assert_eq!(claim(&packed).unwrap(), Claim { character: "Rebecca".into(), mission: 768, score: 2020, seconds: 100.5, frames: 1, rules: 1 });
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
