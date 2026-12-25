//! the server: a database, the replays in a folder, and the API over HTTP
//!
//! It never holds or needs the game: what it looks at is how a run's score climbs (score.rs).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::{pack, score, Board, Entry, Info, Player, Problem, Run, RunStatus, Status, API, MAX_REPLAY, RULES};

/// leaderboard.toml, made on the first start
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    /// the address and port it listens at
    pub listen: String,
    /// the rules numbers it takes runs of
    pub rules: Vec<u32>,
    /// a run whose score climbs by more than this in a second is turned down
    pub most_points_a_second: u32,
}

impl Default for Config {
    fn default() -> Config {
        Config { name: "Mercenaries 3D leaderboard".into(), listen: "0.0.0.0:8733".into(), rules: vec![RULES], most_points_a_second: score::MOST_A_SECOND }
    }
}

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
                 uploaded INTEGER NOT NULL, hash TEXT NOT NULL UNIQUE,
                 mission INTEGER, character TEXT, score INTEGER, seconds REAL, run TEXT);
             CREATE INDEX IF NOT EXISTS boards ON runs (mission, status, score);",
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
            ("GET", ["runs", id, "replay"]) => self.replay(id),
            _ => Err((404, "there's no such thing in this API".into())),
        }
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn key<'a>(request: &Request<'a>) -> Result<&'a str, (u16, String)> {
        request.key.filter(|key| key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())).ok_or((401, "a player's key is missing".into()))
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
        let (claim, checks) = pack::claim(request.body).map_err(|error| (400, error))?;
        if !self.config.rules.contains(&claim.rules) {
            return Err((422, "this server doesn't take runs of this version of the game".into()));
        }
        let run = claim.run();
        let hash = {
            use sha2::Digest;
            crate::hex(&sha2::Sha256::digest(request.body))
        };
        let mut db = self.db();
        // the same file again: how that one stands
        let same: Option<(String, i64)> = db.query_row("SELECT id, player FROM runs WHERE hash = ?1", [&hash], |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(broken)?;
        if let Some((id, owner)) = same {
            if owner != player {
                return Err((409, "that's another player's run".into()));
            }
            drop(db);
            return json(200, &self.status(&id)?);
        }
        let id = crate::random_key()[..16].to_owned();
        if let Some(reason) = score::jump(&checks, run.score, self.config.most_points_a_second) {
            db.execute("INSERT INTO runs (id, player, status, reason, uploaded, hash) VALUES (?1, ?2, 'rejected', ?3, ?4, ?5)", params![id, player, reason, now(), hash]).map_err(broken)?;
            return json(200, &RunStatus { id, status: Status::Rejected, reason: Some(reason), run: None });
        }
        let best: Option<(String, u32, f64)> = db
            .query_row("SELECT id, score, seconds FROM runs WHERE player = ?1 AND mission = ?2 AND character = ?3 AND status = 'valid'", params![player, run.mission, run.character], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()
            .map_err(broken)?;
        if best.as_ref().is_some_and(|(_, score, seconds)| !better((run.score, f64::from(run.seconds)), (*score, *seconds))) {
            return json(200, &RunStatus { id: String::new(), status: Status::NotBetter, reason: None, run: None });
        }
        std::fs::write(self.file(&id), request.body).map_err(broken)?;
        let deal = db.transaction().map_err(broken)?;
        if let Some((old, ..)) = &best {
            deal.execute("UPDATE runs SET status = 'beaten' WHERE id = ?1", [old]).map_err(broken)?;
        }
        let text = serde_json::to_string(&run).map_err(broken)?;
        deal.execute(
            "INSERT INTO runs (id, player, status, uploaded, hash, mission, character, score, seconds, run) VALUES (?1, ?2, 'valid', ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, player, now(), hash, run.mission, run.character, run.score, f64::from(run.seconds), text],
        )
        .map_err(broken)?;
        deal.commit().map_err(broken)?;
        if let Some((old, ..)) = best {
            let _ = std::fs::remove_file(self.file(&old));
        }
        json(201, &RunStatus { id, status: Status::Valid, reason: None, run: Some(run) })
    }

    fn file(&self, id: &str) -> PathBuf {
        self.replays.join(format!("{id}.mercsreplay"))
    }

    fn status(&self, id: &str) -> Result<RunStatus, (u16, String)> {
        let row: Option<(String, Option<String>, Option<String>)> = self.db().query_row("SELECT status, reason, run FROM runs WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional().map_err(broken)?;
        let (status, reason, run) = row.ok_or((404, "there's no such run".to_owned()))?;
        Ok(RunStatus { id: id.to_owned(), status: Status::of(&status).ok_or_else(|| broken("a status it doesn't know"))?, reason, run: run.and_then(|run| serde_json::from_str(&run).ok()) })
    }

    /// anyone may watch what's on the board
    fn replay(&self, id: &str) -> Handled {
        if self.status(id)?.status != Status::Valid {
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
            let server = Server::open(&dir, Config::default()).unwrap();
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

        fn upload(&self, player: u8, character: &str, score: u32, seconds: f32) -> (u16, serde_json::Value) {
            let dir = pack::tests::folder(&format!("{}-{player}-{character}-{score}", self.dir.file_name().unwrap().to_string_lossy()), character, score, seconds);
            let packed = pack::pack(&dir).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            self.ask("POST", "/api/v1/runs", Some(&key(player)), &packed)
        }

        fn valid(&self, player: u8, character: &str, score: u32, seconds: f32) -> String {
            let (status, run) = self.upload(player, character, score, seconds);
            assert_eq!((status, run["status"].as_str()), (201, Some("valid")));
            run["id"].as_str().unwrap().to_owned()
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
        assert_eq!(test.upload(1, "Rebecca", 5999, 90.0).1["status"], "not_better");
        assert_eq!(test.board()[0], line(1, "Chuddling", "Rebecca", 6000));
        assert_eq!(test.board().len(), 3);
        // a beaten run's replay isn't kept
        assert_eq!(std::fs::read_dir(test.dir.join("replays")).unwrap().count(), 3);
    }

    #[test]
    fn a_jump_is_turned_down() {
        let test = Test::new("jump");
        let dir = pack::tests::folder(&format!("jump-{}", std::process::id()), "Chris", 9000, 100.0);
        std::fs::write(dir.join("checks.txt"), "60: 1.0 9.0 400 0.0 0.0 0.0 0\n120: 2.0 8.0 99999 0.0 0.0 0.0 0\nend: - 99999 0\n").unwrap();
        let meta = std::fs::read_to_string(dir.join("meta.toml")).unwrap().replace("9000", "99999");
        std::fs::write(dir.join("meta.toml"), meta).unwrap();
        let packed = pack::pack(&dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        for _ in 0..2 {
            let (_, run) = test.ask("POST", "/api/v1/runs", Some(&key(1)), &packed);
            assert_eq!((run["status"].as_str(), run["reason"].as_str()), (Some("rejected"), Some("the score jumps by 99599 points at 0:02")));
        }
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
        assert_eq!(test.upload(3, "Chris", 1, 1.0).0, 401);
        assert_eq!(test.ask("POST", "/api/v1/runs", Some(&key(1)), b"nonsense").0, 400);
        test.valid(1, "Chris", 5000, 100.0);
        // someone else's replay sent as one's own
        assert_eq!(test.upload(2, "Chris", 5000, 100.0).0, 409);
        assert!(test.server.ban("Chuddling", true).unwrap());
        assert_eq!((test.board(), test.upload(1, "Jill", 1, 1.0).0), (vec![], 403));
    }

    #[test]
    fn replays_show_while_on_the_board() {
        let test = Test::new("shown");
        let id = test.valid(1, "Chris", 5000, 100.0);
        let path = format!("/api/v1/runs/{id}/replay");
        assert_eq!(test.ask("GET", &path, None, b"").0, 200);
        assert!(test.server.remove(&id).unwrap());
        assert_eq!((test.ask("GET", &path, None, b"").0, test.board()), (404, vec![]));
    }
}
