//! the program for hosts: `serve` runs the server, `check` plays the waiting replays w/ the host's own copy of the game

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mercs_leaderboard::client::{address, Client};
use mercs_leaderboard::server::{serve, Config, Server};
use mercs_leaderboard::{pack, Outcome};

const USAGE: &str = "\
mercs-leaderboard - leaderboards for Resident Evil: The Mercenaries 3D runs

usage:
  mercs-leaderboard serve [--folder <folder>]
      runs the server. The folder (default: leaderboard) gets a
      leaderboard.toml with the settings on the first start.

  mercs-leaderboard check --server <address> --key <checker_key>
        --zakuro <zakuro program> --game <game file>
        [--recompiled <library>] [--data <folder>] [--once]
      plays the replays that wait and tells the server what they come to.
      Needs your own copy of the game; can run on another computer.

  mercs-leaderboard remove <run id> [--folder <folder>]
  mercs-leaderboard ban <player> [--folder <folder>]
  mercs-leaderboard unban <player> [--folder <folder>]
";

/// a replay longer than this is given up on
const CHECK_LIMIT: Duration = Duration::from_secs(40 * 60);

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    if let Err(error) = run(std::env::args().skip(1).collect()) {
        eprintln!("mercs-leaderboard: {error}");
        std::process::exit(1);
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let value = |name: &str| args.iter().position(|arg| arg == name).and_then(|at| args.get(at + 1)).cloned();
    let needed = |name: &str| value(name).ok_or_else(|| format!("{name} is missing\n\n{USAGE}"));
    let folder = PathBuf::from(value("--folder").unwrap_or_else(|| "leaderboard".into()));
    let what = || args.get(1).cloned().ok_or_else(|| USAGE.to_owned());
    match args.first().map(String::as_str) {
        Some("serve") => serve(&Server::open(&folder, config(&folder)?)?),
        Some("remove") => done(Server::open(&folder, config(&folder)?)?.remove(&what()?)?, "there's no such run"),
        Some(word @ ("ban" | "unban")) => done(Server::open(&folder, config(&folder)?)?.ban(&what()?, word == "ban")?, "there's no such player"),
        Some("check") => {
            let checker = Checker {
                client: Client::with_key(&address(&needed("--server")?).ok_or("--server is no address")?, &needed("--key")?),
                zakuro: needed("--zakuro")?.into(),
                game: needed("--game")?.into(),
                recompiled: value("--recompiled").map(PathBuf::from),
                data: value("--data").map(PathBuf::from),
            };
            checker.run(args.iter().any(|arg| arg == "--once"))
        }
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    }
}

fn done(found: bool, otherwise: &str) -> Result<(), String> {
    if found { Ok(println!("done")) } else { Err(otherwise.into()) }
}

fn config(folder: &Path) -> Result<Config, String> {
    let path = folder.join("leaderboard.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let config: Config = toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
            // the default is a new one each time, which no checker would have
            if !text.contains("checker_key") {
                return Err(format!("{} has no checker_key", path.display()));
            }
            Ok(config)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::default();
            std::fs::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
            std::fs::write(&path, toml::to_string(&config).map_err(|error| error.to_string())?).map_err(|error| format!("{}: {error}", path.display()))?;
            println!("made {}, the checker's key is in it", path.display());
            Ok(config)
        }
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

struct Checker {
    client: Client,
    zakuro: PathBuf,
    game: PathBuf,
    recompiled: Option<PathBuf>,
    data: Option<PathBuf>,
}

impl Checker {
    fn run(&self, once: bool) -> Result<(), String> {
        log::info!("checking for {}", self.client.info()?.name);
        loop {
            match self.client.next_job() {
                Ok(Some(job)) => {
                    let start = Instant::now();
                    let outcome = self.check(&job.id).unwrap_or_else(|reason| Outcome::Failed { reason });
                    log::info!("{} in {:.0} s: {outcome:?}", job.id, start.elapsed().as_secs_f32());
                    if let Err(error) = self.client.checked(&job.id, &outcome) {
                        log::warn!("{error}");
                    }
                    if matches!(outcome, Outcome::Failed { .. }) {
                        std::thread::sleep(Duration::from_secs(5));
                    }
                    continue;
                }
                Ok(None) if once => return Ok(()),
                Ok(None) => {}
                Err(error) if once => return Err(error),
                Err(error) => log::warn!("{error}"),
            }
            std::thread::sleep(Duration::from_secs(15));
        }
    }

    fn check(&self, id: &str) -> Result<Outcome, String> {
        let packed = self.client.replay(id)?;
        let dir = std::env::temp_dir().join(format!("mercs-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let outcome = match pack::unpack(&packed, &dir) {
            Ok(()) => self.play(&dir),
            Err(reason) => Ok(Outcome::Rejected { reason }),
        };
        let _ = std::fs::remove_dir_all(&dir);
        outcome
    }

    /// has the game play it, and takes the line it prints at the end
    fn play(&self, dir: &Path) -> Result<Outcome, String> {
        let mut command = Command::new(&self.zakuro);
        command.arg(&self.game).arg("--check-replay").arg(dir).arg("--mute");
        if let Some(recompiled) = &self.recompiled {
            command.arg("--recompiled").arg(recompiled);
        }
        if let Some(data) = &self.data {
            command.arg("--data").arg(data);
        }
        let mut child = command.stdout(Stdio::piped()).spawn().map_err(|error| format!("{}: {error}", self.zakuro.display()))?;
        let mut out = child.stdout.take().expect("piped");
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut out, &mut text);
            text
        });
        let start = Instant::now();
        while child.try_wait().map_err(|error| error.to_string())?.is_none() {
            if start.elapsed() > CHECK_LIMIT {
                let _ = child.kill();
                let _ = child.wait();
                return Err("it took too long".into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let text = reader.join().map_err(|_| "the game's output couldn't be read")?;
        text.lines().rev().find_map(|line| serde_json::from_str(line).ok()).ok_or_else(|| "the game stopped without a word".into())
    }
}
