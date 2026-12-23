//! a save state w/o the game's own data in it, for files players share
//!
//! Most of a game's memory is copies of its files: the program, models, textures, sounds. Here each stretch of memory
//! that's a copy is kept as where it comes from (a RomFS file, an entry of an .arc of it, or the program), and only the
//! rest, what the game made while running, is stored. It's put back together from the player's own copy of the game.
//!
//! Finding the copies: 16 byte windows of memory are picked by their content (about 1 in 8), then every file is walked
//! byte by byte, and where a picked window shows up the match is followed both ways as far as it goes. Picking by content
//! finds copies at any alignment w/o an index of the whole game.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{section, Reader, MAGIC};
use crate::System;

const LEAN_MAGIC: &[u8; 8] = b"ZAKULEAN";
const LEAN_VERSION: u32 = 1;
const WINDOW: usize = 16;
/// a file that gives less than this in all isn't worth asking a player's game for, such matches are chance
const LEAST_FROM_A_FILE: usize = 256;
const LEAST_RUN: usize = 24;
const SEEN_BITS: usize = 25;
/// the places in memory w/ the same content that are followed
const SAME_WINDOWS: u32 = 64;
/// the part of a state VRAM is
const VRAM_PART: usize = 2;

/// the game's own data to look in, readable from another thread
pub struct GameFiles {
    image: Arc<zakuro_fs::RomImage>,
    /// path, place in the image, size
    files: Vec<(String, u64, u64)>,
    code: Vec<u8>,
}

/// where a stretch comes from: a file, or the entry of an archive
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Source {
    path: String,
    /// the entry in the archive, unpacked; none is the file as it is
    entry: Option<u32>,
}

const CODE: &str = ":code";

/// a stretch of memory that's a copy: how far after the last one it starts, its length, which source and where in it
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Run {
    gap: u32,
    length: u32,
    source: u32,
    at: u32,
}

#[derive(Serialize, Deserialize)]
struct Part {
    size: u64,
    /// of the part put together, to tell another version of the game
    hash: u64,
    runs: Vec<Run>,
}

#[derive(Serialize, Deserialize)]
struct Head {
    /// the state's header, as it was
    header: Vec<u8>,
    sources: Vec<Source>,
    parts: Vec<Part>,
}

/// what making a lean state did, for the log
#[derive(Clone, Copy, Debug, Default)]
pub struct LeanStats {
    /// bytes that aren't 0 in the whole state
    pub full: usize,
    /// of those, the ones still stored
    pub kept: usize,
    pub sources: usize,
}

impl GameFiles {
    /// none when no game is loaded from a file
    pub fn of(system: &System) -> Option<GameFiles> {
        let title = system.title.as_ref()?;
        let mut files = Vec::new();
        if let Some(fs) = &title.romfs {
            let mut dirs = vec![(fs.root().ok()?, String::new())];
            while let Some((dir, path)) = dirs.pop() {
                for (_, file) in fs.files(&dir) {
                    files.push((format!("{path}/{}", file.name), fs.file_data_offset(&file), file.data_size));
                }
                for (_, sub) in fs.subdirs(&dir) {
                    let path = format!("{path}/{}", sub.name);
                    dirs.push((sub, path));
                }
            }
        }
        files.sort();
        Some(GameFiles { image: title.shared_image(), files, code: title.code().ok()? })
    }

    fn file(&self, path: &str) -> Option<&[u8]> {
        if path == CODE {
            return Some(&self.code);
        }
        let index = self.files.binary_search_by(|(name, ..)| name.as_str().cmp(path)).ok()?;
        self.bytes(index)
    }

    fn bytes(&self, index: usize) -> Option<&[u8]> {
        let (_, at, size) = &self.files[index];
        let at = usize::try_from(*at).ok()?;
        self.image.data().get(at..at.checked_add(usize::try_from(*size).ok()?)?)
    }

    fn source(&self, source: &Source) -> Option<std::borrow::Cow<'_, [u8]>> {
        let file = self.file(&source.path)?;
        match source.entry {
            None => Some(file.into()),
            Some(entry) => unpack(file, entry).map(Into::into),
        }
    }

    /// a file and all that's packed in it, by its number, the program after the last one
    fn each_of(&self, index: usize, mut take: impl FnMut(Source, &[u8])) {
        let Some((path, ..)) = self.files.get(index) else {
            return take(Source { path: CODE.into(), entry: None }, &self.code);
        };
        let Some(bytes) = self.bytes(index) else { return };
        take(Source { path: path.clone(), entry: None }, bytes);
        for entry in 0..entries(bytes) {
            if let Some(unpacked) = unpack(bytes, entry) {
                take(Source { path: path.clone(), entry: Some(entry) }, &unpacked);
            }
        }
    }
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// how many files a Capcom .arc holds, 0 for anything else
fn entries(file: &[u8]) -> u32 {
    if file.starts_with(b"ARC\0") { word(file, 4).map_or(0, |word| word >> 16) } else { 0 }
}

/// a file of an .arc, unpacked. after a 12 byte header each has 80 bytes: name, type, packed and unpacked size, place
fn unpack(file: &[u8], entry: u32) -> Option<Vec<u8>> {
    if entry >= entries(file) {
        return None;
    }
    let at = 12 + entry as usize * 80;
    let (packed, size, place) = (word(file, at + 68)? as usize, word(file, at + 72)? & 0x1FFF_FFFF, word(file, at + 76)? as usize);
    let data = file.get(place..place.checked_add(packed)?)?;
    let mut out = Vec::with_capacity(size as usize);
    flate2::read::ZlibDecoder::new(data).read_to_end(&mut out).ok()?;
    Some(out)
}

fn halves(window: &[u8]) -> (u64, u64) {
    (u64::from_le_bytes(window[..8].try_into().unwrap()), u64::from_le_bytes(window[8..16].try_into().unwrap()))
}

/// the window's key if it's one of the picked, none for blank or repeating ones, which match everywhere
#[inline]
fn pick(window: &[u8]) -> Option<u32> {
    let (a, b) = halves(window);
    let hash = (a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    let hash = hash ^ (hash >> 32);
    (hash & 7 == 0 && a != b && a != 0 && b != 0).then_some((hash >> 3) as u32)
}

fn hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64 ^ bytes.len() as u64;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        hash = (hash ^ u64::from_le_bytes(chunk.try_into().unwrap())).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        hash ^= hash >> 29;
    }
    for &byte in chunks.remainder() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

/// a found copy: memory from `at` on is the source's from `from` on
struct Found {
    at: usize,
    from: usize,
    length: usize,
    source: u32,
}

/// the picked windows of a memory, by key: a table of the last place of each, and each place's one b4 it
struct Windows {
    /// a bit for each key there is, by its low bits: most of the game isn't in memory, and this says so w/o leaving the cache
    seen: Vec<u64>,
    /// the last place, and how many there are
    last: HashMap<u32, (u32, u32), std::hash::BuildHasherDefault<Same>>,
    places: Vec<(u32, u32)>,
}

/// keys are hashes already
#[derive(Default)]
struct Same(u64);

impl std::hash::Hasher for Same {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("only u32 keys")
    }
    fn write_u32(&mut self, key: u32) {
        self.0 = u64::from(key).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

impl Windows {
    fn of(memory: &[u8]) -> Windows {
        let mut windows = Windows { seen: vec![0; 1 << (SEEN_BITS - 6)], last: HashMap::default(), places: Vec::new() };
        let mut at = 0;
        while at + WINDOW <= memory.len() {
            // blank memory goes by fast
            if at % 64 == 0 && memory.get(at..at + 64).is_some_and(|line| line.iter().all(|&byte| byte == 0)) {
                at += 64;
                continue;
            }
            if let Some(key) = pick(&memory[at..at + WINDOW]) {
                let index = windows.places.len() as u32 + 1;
                let slot = windows.last.entry(key).or_default();
                let before = slot.0;
                *slot = (index, slot.1 + 1);
                windows.places.push((at as u32, before));
                let bit = key as usize & ((1 << SEEN_BITS) - 1);
                windows.seen[bit / 64] |= 1 << (bit % 64);
            }
            at += 1;
        }
        windows
    }

    fn find(&self, memory: &[u8], source: u32, bytes: &[u8], found: &mut Vec<Found>) {
        let mut from = 0;
        // the copies being walked along, by how far apart memory and file are, and where in the file each ends
        let mut going: Vec<(usize, usize)> = Vec::new();
        while from + WINDOW <= bytes.len() {
            let window = &bytes[from..from + WINDOW];
            let Some(key) = pick(window) else {
                from += 1;
                continue;
            };
            let bit = key as usize & ((1 << SEEN_BITS) - 1);
            let Some(&(last, places)) = (self.seen[bit / 64] >> (bit % 64) & 1 != 0).then(|| self.last.get(&key)).flatten() else {
                from += 1;
                continue;
            };
            // a window that's all over memory leads nowhere, the copy it's in is found by its other ones
            if places > SAME_WINDOWS {
                from += 1;
                continue;
            }
            going.retain(|&(_, end)| end > from);
            let mut place = last;
            while place != 0 {
                let (at, before) = self.places[place as usize - 1];
                place = before;
                let at = at as usize;
                let apart = at.wrapping_sub(from);
                if going.iter().any(|&(other, _)| other == apart) || memory[at..at + WINDOW] != *window {
                    continue;
                }
                let on = same(&memory[at..], &bytes[from..]);
                let back = memory[..at].iter().rev().zip(bytes[..from].iter().rev()).take_while(|(a, b)| a == b).count();
                going.push((apart, from + on));
                if on + back >= LEAST_RUN {
                    found.push(Found { at: at - back, from: from - back, length: on + back, source });
                }
            }
            from += 1;
        }
    }
}

/// how many bytes both start w/
fn same(a: &[u8], b: &[u8]) -> usize {
    let mut at = 0;
    for (a, b) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
        if a != b {
            break;
        }
        at += 8;
    }
    at + a[at..].iter().zip(&b[at..]).take_while(|(a, b)| a == b).count()
}

/// memory from the found copies, each place from the one going on the longest from there
fn cover(mut found: Vec<Found>, given: &mut HashMap<u32, usize>) -> Vec<Found> {
    found.sort_by_key(|copy| (copy.at, std::cmp::Reverse(copy.length), copy.source));
    let mut runs: Vec<Found> = Vec::new();
    let mut end = 0;
    let mut next = 0;
    while next < found.len() {
        // of all starting at or b4 the end, the one reaching furthest; none reaching on, the next start
        let mut best: Option<(usize, usize)> = None;
        while next < found.len() && found[next].at <= end {
            let reach = found[next].at + found[next].length;
            if reach > end && best.is_none_or(|(_, far)| reach > far) {
                best = Some((next, reach));
            }
            next += 1;
        }
        let (index, reach) = match best {
            Some(best) => best,
            None if next < found.len() => {
                end = found[next].at;
                continue;
            }
            None => break,
        };
        let copy = &found[index];
        let skip = end - copy.at;
        if reach - end >= 8 {
            runs.push(Found { at: end, from: copy.from + skip, length: reach - end, source: copy.source });
            *given.entry(copy.source).or_default() += reach - end;
        }
        end = reach;
    }
    runs
}

fn header(state: &[u8]) -> Result<(&[u8], Reader<'_>), String> {
    let mut reader = Reader(state);
    if reader.take(MAGIC.len())? != MAGIC {
        return Err("it is not a saved state".into());
    }
    let length = reader.u32()? as usize;
    reader.take(length)?;
    reader.u64()?;
    let size = state.len() - reader.0.len();
    Ok((&state[..size], reader))
}

/// every copy of the game's files in memory. a few threads share the files, the order they come out in is always the same
fn search(game: &GameFiles, windows: &Windows, memory: &[u8], stop: &AtomicBool) -> (Vec<Source>, Vec<Found>) {
    let threads = std::thread::available_parallelism().map_or(1, |cores| cores.get() / 2).clamp(1, 4);
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index > game.files.len() || stop.load(Ordering::Relaxed) {
                return done;
            }
            game.each_of(index, |source, bytes| {
                let mut found = Vec::new();
                windows.find(memory, 0, bytes, &mut found);
                if !found.is_empty() {
                    done.push((source, found));
                }
            });
        }
    };
    let mut all: Vec<(Source, Vec<Found>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        workers.into_iter().flat_map(|worker| worker.join().expect("the search doesn't fail")).collect()
    });
    all.sort_by(|(a, _), (b, _)| (&a.path, a.entry).cmp(&(&b.path, b.entry)));
    let mut sources = Vec::new();
    let mut copies = Vec::new();
    for (source, found) in all {
        copies.extend(found.into_iter().map(|copy| Found { source: sources.len() as u32, ..copy }));
        sources.push(source);
    }
    (sources, copies)
}

/// the state w/o what the game's files hold. what's left of VRAM is what the GPU drew, pictures of the game, blanked: it
/// draws them again in the first frame
///
/// `stop` set by another thread ends it early, w/ an error
pub fn lean(state: &[u8], game: &GameFiles, stop: &AtomicBool) -> Result<(Vec<u8>, LeanStats), String> {
    let (header, mut reader) = header(state)?;
    let mut parts = Vec::new();
    while !reader.0.is_empty() {
        parts.push(reader.section()?);
    }
    // all of it in a row, so each file is walked once
    let starts: Vec<usize> = parts.iter().scan(0, |end, part| { let at = *end; *end += part.len(); Some(at) }).collect();
    let memory = parts.concat();
    drop(parts);
    let windows = Windows::of(&memory);
    let (sources, mut found) = search(game, &windows, &memory, stop);
    if stop.load(Ordering::Relaxed) {
        return Err("stopped".into());
    }
    drop(windows);

    // a first go tells the files that count, the second one covers from those alone
    let mut given = HashMap::new();
    cover(found.iter().map(|copy: &Found| Found { ..*copy }).collect(), &mut given);
    let mut used: Vec<u32> = given.into_iter().filter(|(_, bytes)| *bytes >= LEAST_FROM_A_FILE).map(|(source, _)| source).collect();
    used.sort_unstable();
    let number: HashMap<u32, u32> = used.iter().enumerate().map(|(number, &source)| (source, number as u32)).collect();
    found.retain(|copy| number.contains_key(&copy.source));
    let covered = cover(found, &mut HashMap::new());

    let mut stats = LeanStats { sources: used.len(), ..Default::default() };
    let mut head = Head { header: header.to_vec(), sources: used.iter().map(|&source| sources[source as usize].clone()).collect(), parts: Vec::new() };
    let mut rest = Vec::new();
    for (index, &start) in starts.iter().enumerate() {
        let stop = starts.get(index + 1).copied().unwrap_or(memory.len());
        let mut part = memory[start..stop].to_vec();
        stats.full += part.iter().filter(|&&byte| byte != 0).count();
        // a copy going over from one part to the next is cut in two
        let runs: Vec<Found> = covered
            .iter()
            .filter(|run| run.at < stop && run.at + run.length > start)
            .map(|run| {
                let at = run.at.max(start);
                Found { at: at - start, from: run.from + (at - run.at), length: (run.at + run.length).min(stop) - at, source: run.source }
            })
            .collect();
        if index == VRAM_PART {
            let mut end = 0;
            for run in &runs {
                part[end..run.at].fill(0);
                end = run.at + run.length;
            }
            part[end..].fill(0);
        }
        let hash = hash(&part);
        let mut end = 0;
        let runs = runs
            .iter()
            .map(|run| {
                part[run.at..run.at + run.length].fill(0);
                let gap = (run.at - end) as u32;
                end = run.at + run.length;
                Run { gap, length: run.length as u32, source: number[&run.source], at: run.from as u32 }
            })
            .collect();
        stats.kept += part.iter().filter(|&&byte| byte != 0).count();
        head.parts.push(Part { size: part.len() as u64, hash, runs });
        rest.push(part);
    }

    let mut out = LEAN_MAGIC.to_vec();
    out.extend_from_slice(&LEAN_VERSION.to_le_bytes());
    let mut packer = flate2::write::ZlibEncoder::new(out, flate2::Compression::default());
    let head = postcard::to_allocvec(&head).map_err(|error| format!("the state could not be written, {error}"))?;
    let write = |packer: &mut flate2::write::ZlibEncoder<Vec<u8>>, bytes: &[u8]| packer.write_all(bytes).map_err(|error| error.to_string());
    write(&mut packer, &(head.len() as u64).to_le_bytes())?;
    write(&mut packer, &head)?;
    for part in &rest {
        write(&mut packer, part)?;
    }
    Ok((packer.finish().map_err(|error| error.to_string())?, stats))
}

/// the whole state again, from a lean one and the player's own game
pub fn whole(lean: &[u8], game: &GameFiles) -> Result<Vec<u8>, String> {
    let mut reader = Reader(lean);
    if reader.take(LEAN_MAGIC.len())? != LEAN_MAGIC {
        return Err("it is not a start of a replay".into());
    }
    if reader.u32()? != LEAN_VERSION {
        return Err("it was made by another version of the program".into());
    }
    let damaged = |error: std::io::Error| format!("the replay's start is damaged, {error}");
    let mut unpacker = flate2::read::ZlibDecoder::new(reader.0);
    let mut size = [0u8; 8];
    unpacker.read_exact(&mut size).map_err(damaged)?;
    let mut head = Vec::new();
    // take keeps a made up size from asking for all the memory there is
    (&mut unpacker).take(u64::from_le_bytes(size).min(1 << 28)).read_to_end(&mut head).map_err(damaged)?;
    let head: Head = postcard::from_bytes(&head).map_err(|error| format!("the replay's start is damaged, {error}"))?;
    let other = || "it needs the same version of the game it was recorded with".to_owned();
    let sources = head.sources.iter().map(|source| game.source(source).ok_or_else(other)).collect::<Result<Vec<_>, _>>()?;
    let mut out = head.header;
    for part in &head.parts {
        if part.size > 1 << 28 {
            return Err("the replay's start is damaged".into());
        }
        let mut memory = vec![0u8; part.size as usize];
        unpacker.read_exact(&mut memory).map_err(damaged)?;
        let mut end = 0usize;
        for run in &part.runs {
            let at = end + run.gap as usize;
            end = at + run.length as usize;
            let from = run.at as usize;
            let bytes = sources.get(run.source as usize).and_then(|source| source.get(from..from + run.length as usize)).ok_or_else(other)?;
            memory.get_mut(at..end).ok_or("the replay's start is damaged")?.copy_from_slice(bytes);
        }
        if hash(&memory) != part.hash {
            return Err(other());
        }
        section(&mut out, &memory);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: u64, size: usize) -> Vec<u8> {
        let mut x = seed;
        (0..size)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    /// copies are found at odd places, the rest is as it was
    #[test]
    fn copies_are_found_and_covered() {
        let source = noise(7, 5000);
        let mut memory = noise(9, 20000);
        memory[3001..5001].copy_from_slice(&source[1003..3003]);
        memory[9000..9700].copy_from_slice(&source[..700]);
        let windows = Windows::of(&memory);
        let mut found = Vec::new();
        windows.find(&memory, 4, &source, &mut found);
        let runs = cover(found, &mut HashMap::new());
        let runs: Vec<_> = runs.iter().map(|run| (run.at, run.from, run.length, run.source)).collect();
        assert_eq!(runs, [(3001, 1003, 2000, 4), (9000, 0, 700, 4)]);
    }
}
