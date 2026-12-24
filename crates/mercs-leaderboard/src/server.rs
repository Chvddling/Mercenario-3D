//! the server: a database, the replays in a folder, and the API over HTTP
//!
//! It never holds or needs the game. Replays wait here until a checker, which has it, fetches and plays them.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::{pack, Board, Entry, Info, Job, Outcome, Player, Problem, Run, RunStatus, Status, API, MAX_REPLAY, RULES};

/// leaderboard.toml, made on the first start
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    /// the address and port it listens at
    pub listen: String,
    /// what the checker shows to be let in, keep it secret
    pub checker_key: String,
    /// the rules numbers it takes runs of
    pub rules: Vec<u32>,
    /// how many runs of a player may wait at once, and of all players
    pub waiting_per_player: u32,
    pub waiting: u32,
}

impl Default for Config {
    fn default() -> Config {
        Config { name: "Mercenaries 3D leaderboard".into(), listen: "0.0.0.0:8733".into(), checker_key: crate::random_key(), rules: vec![RULES], waiting_per_player: 10, waiting: 2000 }
    }
}

/// a checker that took a run and said nothing for this long lost it, seconds
const LEASE: i64 = 45 * 60;
/// after this many tries that didn't come to anything a run is turned down
const TRIES: u32 = 3;
const BOARD_LENGTH: u32 = 500;

pub struct Server {
    config: Config,
    replays: PathBuf,
    db: Mutex<Connection>,
}

/// a request w/o the web server's own types, so tests can make them
pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    /// what came after "Bearer"
    pub key: Option<&'a str>,
    pub body: &'a [u8],
}

pub struct Answer {
    pub status: u16,
    pub body: Vec<u8>,
    pub json: bool,
}

type Handled = Result<Answer, (u16, String)>;

fn json(status: u16, body: &impl Serialize) -> Handled {
    Ok(Answer { status, body: serde_json::to_vec(body).map_err(|error| (500, error.to_string()))?, json: true })
}

fn broken(error: impl std::fmt::Display) -> (u16, String) {
    log::error!("{error}");
    (500, "something broke on the server".into())
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64)
}

impl Server {
    pub fn open(folder: &Path, config: Config) -> Result<Server, String> {
        let replays = folder.join("replays");
        std::fs::create_dir_all(&replays).map_err(|error| format!("{}: {error}", replays.display()))?;
        let db = Connection::open(folder.join("leaderboard.db")).map_err(|error| error.to_string())?;
        db.busy_timeout(std::time::Duration::from_secs(10)).map_err(|error| error.to_string())?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS players (
                 id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE, name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                 since INTEGER NOT NULL, banned INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS runs (
                 id TEXT PRIMARY KEY, player INTEGER NOT NULL REFERENCES players(id), status TEXT NOT NULL, reason TEXT,
                 uploaded INTEGER NOT NULL, hash TEXT NOT NULL UNIQUE, tries INTEGER NOT NULL DEFAULT 0, taken INTEGER,
                 mission INTEGER, character TEXT, score INTEGER, seconds REAL, run TEXT);
             CREATE INDEX IF NOT EXISTS boards ON runs (mission, status, score);
             CREATE INDEX IF NOT EXISTS waiting ON runs (status, uploaded);",
        )
        .map_err(|error| error.to_string())?;
        Ok(Server { config, replays, db: Mutex::new(db) })
    }

    pub fn handle(&self, request: &Request) -> Answer {
        match self.route(request) {
            Ok(answer) => answer,
            Err((status, error)) => Answer { status, body: serde_json::to_vec(&Problem { error }).unwrap_or_default(), json: true },
        }
    }

    fn route(&self, request: &Request) -> Handled {
        let path = request.path.split('?').next().unwrap_or_default();
        let Some(path) = path.strip_prefix("/api/v1/") else { return Err((404, "there's nothing here, the API is at /api/v1".into())) };
        let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
        match (request.method, parts.as_slice()) {
            ("GET", ["info"]) => json(200, &Info { name: self.config.name.clone(), api: API, rules: self.config.rules.clone() }),
            ("PUT", ["me"]) => self.set_name(request),
            ("GET", ["boards", mission]) => self.board(mission.parse().map_err(|_| (400, "a mission is a number".to_owned()))?),
            ("POST", ["runs"]) => self.upload(request),
            ("GET", ["runs", id]) => json(200, &self.status(id)?),
            ("GET", ["runs", id, "replay"]) => self.replay(id, request),
            ("POST", ["check", "next"]) => self.next_job(request),
            ("POST", ["check", id]) => self.checked(id, request),
            _ => Err((404, "there's no such thing in this API".into())),
        }
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn key<'a>(request: &Request<'a>) -> Result<&'a str, (u16, String)> {
        request.key.filter(|key| key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())).ok_or((401, "a player's key is missing".into()))
    }

    fn is_checker(&self, request: &Request) -> bool {
        // of the hashes, so how long it takes says nothing of the key
        request.key.is_some_and(|key| !self.config.checker_key.is_empty() && crate::sha256(key) == crate::sha256(&self.config.checker_key))
    }

    fn set_name(&self, request: &Request) -> Handled {
        let key = crate::sha256(Server::key(request)?);
        let player: Player = serde_json::from_slice(request.body).map_err(|_| (400, "the name is missing".to_owned()))?;
        let name = player.name.trim().to_owned();
        if name.is_empty() || name.chars().count() > 20 || name.chars().any(|c| c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')) {
            return Err((400, "a name is 1 to 20 letters".into()));
        }
        let written = self.db().execute(
            "INSERT INTO players (key, name, since) VALUES (?1, ?2, ?3) ON CONFLICT (key) DO UPDATE SET name = excluded.name",
            params![key, name, now()],
        );
        match written {
            Ok(_) => json(200, &Player { name }),
            Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ConstraintViolation => Err((409, "another player has that name".into())),
            Err(error) => Err(broken(error)),
        }
    }

    fn upload(&self, request: &Request) -> Handled {
        let key = crate::sha256(Server::key(request)?);
        let db = self.db();
        let player: Option<(i64, bool)> = db.query_row("SELECT id, banned FROM players WHERE key = ?1", [&key], |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(broken)?;
        let Some((player, banned)) = player else { return Err((401, "pick a name first".into())) };
        if banned {
            return Err((403, "the host doesn't take this player's runs".into()));
        }
        drop(db);
        if request.body.len() > MAX_REPLAY {
            return Err((413, "the replay is too big".into()));
        }
        let claim = pack::claim(request.body).map_err(|error| (400, error))?;
        if !self.config.rules.contains(&claim.rules) {
            return Err((422, "this server doesn't take runs of this version of the game".into()));
        }
        let hash = {
            use sha2::Digest;
            crate::hex(&sha2::Sha256::digest(request.body))
        };
        let db = self.db();
        // the same file again: how that one stands
        let same: Option<(String, i64)> = db.query_row("SELECT id, player FROM runs WHERE hash = ?1", [&hash], |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(broken)?;
        if let Some((id, owner)) = same {
            if owner != player {
                return Err((409, "that's another player's run".into()));
            }
            drop(db);
            return json(200, &self.status(&id)?);
        }
        // a lie here only keeps the player's own run off the board
        let best: Option<(u32, f64)> = db
            .query_row("SELECT score, seconds FROM runs WHERE player = ?1 AND mission = ?2 AND character = ?3 AND status = 'valid'", params![player, claim.mission, claim.character], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()
            .map_err(broken)?;
        if best.is_some_and(|best| !better((claim.score, f64::from(claim.seconds)), best)) {
            return json(200, &RunStatus { id: String::new(), status: Status::NotBetter, reason: None, run: None });
        }
        let waiting = |whose: &str| db.query_row(&format!("SELECT COUNT(*) FROM runs WHERE status = 'pending' {whose}"), [], |row| row.get::<_, u32>(0)).map_err(broken);
        if waiting(&format!("AND player = {player}"))? >= self.config.waiting_per_player || waiting("")? >= self.config.waiting {
            return Err((429, "too many runs are waiting to be checked, try again later".into()));
        }
        let id = crate::random_key()[..16].to_owned();
        std::fs::write(self.file(&id), request.body).map_err(broken)?;
        db.execute("INSERT INTO runs (id, player, status, uploaded, hash) VALUES (?1, ?2, 'pending', ?3, ?4)", params![id, player, now(), hash]).map_err(broken)?;
        json(202, &RunStatus { id, status: Status::Pending, reason: None, run: None })
    }

    fn file(&self, id: &str) -> PathBuf {
        self.replays.join(format!("{id}.mercsreplay"))
    }

    fn status(&self, id: &str) -> Result<RunStatus, (u16, String)> {
        let row: Option<(String, Option<String>, Option<String>)> = self.db().query_row("SELECT status, reason, run FROM runs WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional().map_err(broken)?;
        let (status, reason, run) = row.ok_or((404, "there's no such run".to_owned()))?;
        Ok(RunStatus { id: id.to_owned(), status: Status::of(&status).ok_or_else(|| broken("a status it doesn't know"))?, reason, run: run.and_then(|run| serde_json::from_str(&run).ok()) })
    }

    /// anyone may watch what's on the board; what's still to be checked is the checker's
    fn replay(&self, id: &str, request: &Request) -> Handled {
        let status = self.status(id)?.status;
        if status != Status::Valid && !(status == Status::Pending && self.is_checker(request)) {
            return Err((404, "there's no replay of that run here".into()));
        }
        Ok(Answer { status: 200, body: std::fs::read(self.file(id)).map_err(broken)?, json: false })
    }

    fn board(&self, mission: u32) -> Handled {
        let db = self.db();
        let mut query = db
            .prepare_cached(
                "SELECT runs.id, players.name, runs.uploaded, runs.run FROM runs JOIN players ON players.id = runs.player
                 WHERE runs.mission = ?1 AND runs.status = 'valid' AND players.banned = 0
                 ORDER BY runs.score DESC, runs.seconds ASC, runs.uploaded ASC LIMIT ?2",
            )
            .map_err(broken)?;
        let rows = query.query_map(params![mission, BOARD_LENGTH], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, String>(3)?))).map_err(broken)?;
        let mut entries: Vec<Entry> = Vec::new();
        for (index, row) in rows.enumerate() {
            let (id, player, uploaded, run) = row.map_err(broken)?;
            let run: Run = serde_json::from_str(&run).map_err(broken)?;
            // the same score in the same time is the same rank
            let rank = entries.last().filter(|last| (last.run.score, last.run.seconds) == (run.score, run.seconds)).map_or(index as u32 + 1, |last| last.rank);
            entries.push(Entry { rank, id, player, uploaded, run });
        }
        json(200, &Board { mission, entries })
    }

    fn next_job(&self, request: &Request) -> Handled {
        if !self.is_checker(request) {
            return Err((401, "that's for the checker".into()));
        }
        let db = self.db();
        let id: Option<String> = db.query_row("SELECT id FROM runs WHERE status = 'pending' AND (taken IS NULL OR taken < ?1) ORDER BY tries, uploaded LIMIT 1", [now() - LEASE], |row| row.get(0)).optional().map_err(broken)?;
        if let Some(id) = &id {
            db.execute("UPDATE runs SET taken = ?1 WHERE id = ?2", params![now(), id]).map_err(broken)?;
        }
        json(200, &id.map(|id| Job { id }))
    }

    fn checked(&self, id: &str, request: &Request) -> Handled {
        if !self.is_checker(request) {
            return Err((401, "that's for the checker".into()));
        }
        let outcome: Outcome = serde_json::from_slice(request.body).map_err(|error| (400, error.to_string()))?;
        let mut db = self.db();
        let deal = db.transaction().map_err(broken)?;
        let player: Option<i64> = deal.query_row("SELECT player FROM runs WHERE id = ?1 AND status = 'pending'", [id], |row| row.get(0)).optional().map_err(broken)?;
        let player = player.ok_or((409, "that run isn't waiting to be checked".to_owned()))?;
        let mut unneeded = Vec::new();
        match outcome {
            Outcome::Valid { run } => {
                let text = serde_json::to_string(&run).map_err(broken)?;
                let best: Option<(String, u32, f64)> = deal
                    .query_row("SELECT id, score, seconds FROM runs WHERE player = ?1 AND mission = ?2 AND character = ?3 AND status = 'valid'", params![player, run.mission, run.character], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                    .optional()
                    .map_err(broken)?;
                let wins = best.as_ref().is_none_or(|(_, score, seconds)| better((run.score, f64::from(run.seconds)), (*score, *seconds)));
                let status = if wins { Status::Valid } else { Status::Beaten };
                if let Some((old, ..)) = best.filter(|_| wins) {
                    deal.execute("UPDATE runs SET status = 'beaten' WHERE id = ?1", [&old]).map_err(broken)?;
                    unneeded.push(old);
                }
                if !wins {
                    unneeded.push(id.to_owned());
                }
                deal.execute(
                    "UPDATE runs SET status = ?1, mission = ?2, character = ?3, score = ?4, seconds = ?5, run = ?6, reason = NULL WHERE id = ?7",
                    params![status.word(), run.mission, run.character, run.score, f64::from(run.seconds), text, id],
                )
                .map_err(broken)?;
            }
            Outcome::Rejected { reason } => {
                deal.execute("UPDATE runs SET status = 'rejected', reason = ?1 WHERE id = ?2", params![reason, id]).map_err(broken)?;
                unneeded.push(id.to_owned());
            }
            Outcome::Failed { reason } => {
                log::warn!("{id} couldn't be checked: {reason}");
                deal.execute("UPDATE runs SET tries = tries + 1, taken = NULL, reason = ?1 WHERE id = ?2", params![reason, id]).map_err(broken)?;
                if deal.execute("UPDATE runs SET status = 'rejected', reason = 'it could not be checked: ' || reason WHERE id = ?1 AND tries >= ?2", params![id, TRIES]).map_err(broken)? > 0 {
                    unneeded.push(id.to_owned());
                }
            }
        }
        deal.commit().map_err(broken)?;
        drop(db);
        for id in unneeded {
            let _ = std::fs::remove_file(self.file(&id));
        }
        json(200, &self.status(id)?)
    }

    /// takes a run off the boards, for the host
    pub fn remove(&self, id: &str) -> Result<bool, String> {
        let removed = self.db().execute("UPDATE runs SET status = 'removed' WHERE id = ?1", [id]).map_err(|error| error.to_string())? > 0;
        if removed {
            let _ = std::fs::remove_file(self.file(id));
        }
        Ok(removed)
    }

    /// hides a player's runs and takes no more of them, or lets them back
    pub fn ban(&self, name: &str, banned: bool) -> Result<bool, String> {
        self.db().execute("UPDATE players SET banned = ?1 WHERE name = ?2", params![banned, name]).map(|changed| changed > 0).map_err(|error| error.to_string())
    }
}

/// a higher score, or the same in less time
fn better(run: (u32, f64), than: (u32, f64)) -> bool {
    run.0 > than.0 || (run.0 == than.0 && run.1 < than.1)
}

/// answers requests until the program is stopped
pub fn serve(server: &Server) -> Result<(), String> {
    let http = tiny_http::Server::http(&server.config.listen).map_err(|error| format!("{}: {error}", server.config.listen))?;
    log::info!("{} listens at {}", server.config.name, server.config.listen);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while let Ok(request) = http.recv() {
                    answer(server, request);
                }
            });
        }
    });
    Ok(())
}

fn answer(server: &Server, mut request: tiny_http::Request) {
    use std::io::Read;
    let mut body = Vec::new();
    let too_big = request.body_length().is_some_and(|length| length > MAX_REPLAY);
    let answer = if too_big || request.as_reader().take(MAX_REPLAY as u64 + 1).read_to_end(&mut body).is_err() {
        Answer { status: 413, body: br#"{"error":"the replay is too big"}"#.to_vec(), json: true }
    } else {
        let key = request.headers().iter().find(|header| header.field.equiv("Authorization")).and_then(|header| header.value.as_str().strip_prefix("Bearer ")).map(str::to_owned);
        let method = request.method().to_string();
        server.handle(&Request { method: &method, path: request.url(), key: key.as_deref(), body: &body })
    };
    log::info!("{} {} {}", answer.status, request.method(), request.url());
    let kind = if answer.json { "application/json" } else { "application/octet-stream" };
    let header = tiny_http::Header::from_bytes("Content-Type", kind).expect("a fine header");
    let _ = request.respond(tiny_http::Response::from_data(answer.body).with_status_code(answer.status).with_header(header));
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Test {
        server: Server,
        dir: PathBuf,
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn key(player: u8) -> String {
        crate::hex(&[player; 32])
    }

    impl Test {
        fn new(name: &str) -> Test {
            let dir = std::env::temp_dir().join(format!("mercs-server-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let server = Server::open(&dir, Config { checker_key: "checker".into(), ..Default::default() }).unwrap();
            let test = Test { server, dir };
            assert_eq!(test.name(1, "Chuddling").0, 200);
            assert_eq!(test.name(2, "Mercenary").0, 200);
            test
        }

        fn ask(&self, method: &str, path: &str, key: Option<&str>, body: &[u8]) -> (u16, serde_json::Value) {
            let answer = self.server.handle(&Request { method, path, key, body });
            (answer.status, serde_json::from_slice(&answer.body).unwrap_or_default())
        }

        fn name(&self, player: u8, name: &str) -> (u16, serde_json::Value) {
            self.ask("PUT", "/api/v1/me", Some(&key(player)), &serde_json::to_vec(&Player { name: name.into() }).unwrap())
        }

        fn upload(&self, player: u8, character: &str, score: u32) -> (u16, serde_json::Value) {
            let dir = pack::tests::folder(&format!("{}-{player}-{character}-{score}", self.dir.file_name().unwrap().to_string_lossy()), character, score);
            let packed = pack::pack(&dir).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            self.ask("POST", "/api/v1/runs", Some(&key(player)), &packed)
        }

        fn check(&self, outcome: impl Fn() -> Outcome) -> serde_json::Value {
            let (_, job) = self.ask("POST", "/api/v1/check/next", Some("checker"), b"");
            let id = job["id"].as_str().expect("a run waits").to_owned();
            self.ask("POST", &format!("/api/v1/check/{id}"), Some("checker"), &serde_json::to_vec(&outcome()).unwrap()).1
        }

        fn valid(&self, player: u8, character: &str, score: u32, seconds: f32) -> serde_json::Value {
            assert_eq!(self.upload(player, character, score).0, 202);
            let character = crate::client::without_costume(character).to_owned();
            self.check(|| Outcome::Valid { run: Run { mission: 768, character: character.clone(), score, seconds, ..Default::default() } })
        }

        fn board(&self) -> Vec<(u32, String, String, u32)> {
            let board: Board = serde_json::from_value(self.ask("GET", "/api/v1/boards/768", None, b"").1).unwrap();
            board.entries.into_iter().map(|entry| (entry.rank, entry.player, entry.run.character, entry.run.score)).collect()
        }
    }

    fn line(rank: u32, player: &str, character: &str, score: u32) -> (u32, String, String, u32) {
        (rank, player.into(), character.into(), score)
    }

    #[test]
    fn one_entry_per_character_the_best_one() {
        let test = Test::new("best");
        test.valid(1, "Chris", 5000, 100.0);
        test.valid(1, "Rebecca", 4000, 100.0);
        test.valid(2, "Chris", 4500, 100.0);
        assert_eq!(test.board(), [line(1, "Chuddling", "Chris", 5000), line(2, "Mercenary", "Chris", 4500), line(3, "Chuddling", "Rebecca", 4000)]);
        // a costume is the same character, and only a better run changes the entry
        test.valid(1, "RebeccaCos2", 6000, 100.0);
        assert_eq!(test.upload(1, "Rebecca", 5999).1["status"], "not_better");
        assert_eq!(test.board()[0], line(1, "Chuddling", "Rebecca", 6000));
        assert_eq!(test.board().len(), 3);
    }

    #[test]
    fn the_checkers_numbers_count() {
        let test = Test::new("numbers");
        assert_eq!(test.upload(1, "Chris", 999_999).0, 202);
        assert_eq!(test.board(), []);
        let status = test.check(|| Outcome::Rejected { reason: "the score was changed".into() });
        assert_eq!((status["status"].as_str(), status["reason"].as_str()), (Some("rejected"), Some("the score was changed")));
        assert_eq!(test.board(), []);
        assert_eq!(std::fs::read_dir(test.dir.join("replays")).unwrap().count(), 0);
    }

    #[test]
    fn a_tie_goes_to_the_shorter_match() {
        let test = Test::new("tie");
        test.valid(1, "Chris", 5000, 120.0);
        test.valid(2, "Jill", 5000, 90.0);
        assert_eq!(test.board()[0].1, "Mercenary");
    }

    #[test]
    fn keys_and_names() {
        let test = Test::new("keys");
        assert_eq!(test.name(3, "chuddling").0, 409);
        assert_eq!(test.name(3, "  ").0, 400);
        assert_eq!(test.upload(3, "Chris", 1).0, 401);
        assert_eq!(test.ask("POST", "/api/v1/check/next", Some(&key(1)), b"").0, 401);
        assert_eq!(test.ask("POST", "/api/v1/runs", Some(&key(1)), b"nonsense").0, 400);
        test.valid(1, "Chris", 5000, 100.0);
        // someone else's replay sent as one's own
        assert_eq!(test.upload(2, "Chris", 5000).0, 409);
        assert!(test.server.ban("Chuddling", true).unwrap());
        assert_eq!((test.board(), test.upload(1, "Jill", 1).0), (vec![], 403));
    }

    #[test]
    fn replays_show_once_valid() {
        let test = Test::new("shown");
        let id = test.upload(1, "Chris", 5000).1["id"].as_str().unwrap().to_owned();
        let path = format!("/api/v1/runs/{id}/replay");
        assert_eq!(test.ask("GET", &path, None, b"").0, 404);
        assert_eq!(test.ask("GET", &path, Some("checker"), b"").0, 200);
        // a check that fails is tried again, then the run's turned down
        for _ in 0..TRIES {
            test.check(|| Outcome::Failed { reason: "no game".into() });
        }
        assert_eq!(test.ask("GET", &format!("/api/v1/runs/{id}"), None, b"").1["status"], "rejected");
    }
}
