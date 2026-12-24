//! Resident Evil: The Mercenaries 3D (USA, Rev 1) specific help: what the game shows, its enemies,
//! its starting points. Everything here reads (and in a few places writes) the game's own memory.

pub mod controls;
pub mod hud;
pub mod intro;
pub mod save;
pub mod weapons;
pub mod mem;

/// the title these addresses are for
pub const TITLE_ID: u64 = 0x0004_0000_0003_5900;

pub const S_ENEMY: u32 = 0x008D_594C;
pub const ENEMY_LIST: u32 = 0x20;
pub const CHICKEN_VTABLE: u32 = 0x0088_4894;
pub const STATE_MANAGER_VTABLE: u32 = 0x0088_8348;

/// every object on the sEnemy list (the chicken included), at most 64
pub fn enemy_objects(mem: &mut mem::Mem) -> Vec<u32> {
    let mut out = Vec::new();
    let Some(manager) = mem.ptr(S_ENEMY) else { return out };
    let sentinel = manager + ENEMY_LIST;
    let mut node = mem.ptr(sentinel + 4);
    while let Some(at) = node.filter(|&at| at != sentinel) {
        if out.len() >= 64 {
            break;
        }
        if let Some(owner) = mem.ptr(at + 0x10) {
            out.push(owner);
        }
        node = mem.ptr(at + 4);
    }
    out
}

/// what one enemy is doing right now
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Enemy {
    pub object: u32,
    pub class: String,
    pub position: [f32; 3],
    pub state: Option<u32>,
    pub state_name: String,
    pub previous: Option<u32>,
    pub chicken: bool,
}

/// the state manager an enemy points to at +0xCF0: +0x30 states, +0x34 count, +0x3C current, +0x40 previous
pub const ENEMY_STATE_MANAGER: u32 = 0xCF0;

pub fn enemies(system: &mut crate::System) -> Vec<Enemy> {
    let mut mem = mem::Mem(system);
    let objects = enemy_objects(&mut mem);
    objects
        .into_iter()
        .map(|object| {
            let chicken = mem.u32(object) == Some(CHICKEN_VTABLE);
            let class = mem.class_name(object).unwrap_or_else(|| format!("{object:08X}"));
            let position = mem.vec3(object + 0x40).unwrap_or_default();
            let mut enemy = Enemy { object, class, position, chicken, ..Default::default() };
            if let Some(manager) = mem.ptr(object + ENEMY_STATE_MANAGER).filter(|&m| mem.u32(m) == Some(STATE_MANAGER_VTABLE)) {
                let now = mem.u32(manager + 0x3C);
                let before = mem.u32(manager + 0x40);
                enemy.state = now.filter(|&n| n < 512);
                enemy.previous = before.filter(|&n| n < 512);
                if let (Some(states), Some(now)) = (mem.ptr(manager + 0x30), enemy.state) {
                    if let Some(state) = mem.ptr(states + now * 4) {
                        enemy.state_name = mem.class_name(state).unwrap_or_default();
                    }
                }
            }
            enemy
        })
        .collect()
}

/// a research helper: the state manager words of every enemy
pub fn probe_state_managers(system: &mut crate::System) -> String {
    let list = enemies(system);
    let mut mem = mem::Mem(system);
    let mut text = String::new();
    if let Some(main) = mem.ptr(0x008B_E7C0) {
        text += &format!("sMain fps {:?} max {:?}\n", mem.f32(main + 0x2C), mem.f32(main + 0x30));
    }
    drop(mem);
    text += &format!("screen {:?} player {:?} start {:?}\ndots {:?}\n", screen(system), player_position(system), start_points(system), minimap_dots(system));
    let mut mem = mem::Mem(system);
    for enemy in list {
        let manager = mem.ptr(enemy.object + ENEMY_STATE_MANAGER).unwrap_or(0);
        let words: Vec<String> = (0..0x18).map(|i| format!("{:08X}", mem.u32(manager + i * 4).unwrap_or(0))).collect();
        text += &format!("{:08X} {} {:?} {:?}/{:?} {}  [{}]\n", enemy.object, enemy.class, enemy.position, enemy.state, enemy.previous, enemy.state_name, words.join(" "));
    }
    text
}

pub const S_MAIN: u32 = 0x008B_E7C0;

/// an update at 60 a second, in the game's 30ths of a second. a frame of the 3DS's screen is 0.501411 of them: a bit less
/// leaves the game a bit behind the clock all the time, so it never waits by the clock but only for the screen, and each
/// update starts as a frame does, when the frontend hands over the input. any closer to it and updates start anywhere in
/// a frame, some seeing an input a frame sooner than others
const STEADY_STEP: f32 = 0.501;

/// sets the game's frame rate: 60 updates a second of half steps, or the original 30.
/// the baked 60 fps fixes look at the step, so they turn themselves off at 30.
///
/// The game measures how long each update took and moves everything by that, so two runs of the same match a few
/// microseconds apart drift away from each other. `steady` has every update take the same step instead: sMain waits for
/// at least mFps/mMaxFps, then clamps to mDeltaTimeLimite, and w/ both at the same the step's always that.
/// a match starts only once a step was shorter than the limit (cMerceStageStartState waits for the loading to calm down),
/// so mGlobalSpeed, applied after the clamp, takes a hundred thousandth off.
///
/// a cheat named like "60 fps" would fight this, it's off w/ `steady` and in step w/ `sixty` otherwise.
pub fn set_sixty(system: &mut crate::System, sixty: bool, steady: bool) {
    for cheat in system.cheats.iter_mut() {
        let name = cheat.name.to_ascii_lowercase().replace(' ', "");
        if name.contains("60fps") {
            cheat.enabled = sixty && !steady;
        }
    }
    let mut mem = mem::Mem(system);
    let Some(main) = mem.ptr(S_MAIN) else { return };
    if mem.f32(main + 0x2C) != Some(30.0) || !mem.0.memory.is_writable(main + 0x30, 0x3C) {
        return;
    }
    let step = if sixty { STEADY_STEP } else { 2.0 * STEADY_STEP };
    // rounded up, so the wait never ends below the limit
    let max = if steady { 30.0 / (step + 0.000_001) } else if sixty { 60.0 } else { 30.0 };
    let limit = if steady { step } else { 16.0 };
    let speed = mem.f32(main + 0x68);
    use zakuro_cpu::Bus;
    mem.0.memory.write32(main + 0x30, max.to_bits());
    mem.0.memory.write32(main + 0x64, limit.to_bits());
    // left alone when the game slows itself down
    if speed == Some(if steady { 1.0 } else { STEADY_SPEED }) {
        mem.0.memory.write32(main + 0x68, if steady { STEADY_SPEED } else { 1f32 }.to_bits());
    }
}

const STEADY_SPEED: f32 = 0.99999;

/// whether the game runs at 60 updates a second right now
pub fn is_sixty(system: &mut crate::System) -> bool {
    let mut mem = mem::Mem(system);
    mem.ptr(S_MAIN).and_then(|main| mem.f32(main + 0x30)).is_some_and(|max| max > 45.0)
}

pub const S_ID_COCKPIT: u32 = 0x008D_586C;
pub const S_GAME_AREA: u32 = 0x008B_E77C;
pub const S_PLAYER: u32 = 0x008D_589C;
pub const S_MISSION: u32 = 0x008D_58D4;
pub const S_NETWORK: u32 = 0x008B_E7C8;
pub const MAP_TABLE: u32 = 0x008D_F158;
pub const MAP_OFFSET: u32 = 0x008B_5B08;
pub const RESULT_SCENE_VTABLE: u32 = 0x0087_F738;
pub const POINT_DATA_VTABLE: u32 = 0x0089_7D80;

/// which kind of screen the game shows, for the single screen layout
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Screen {
    /// menus, loading, pause: both screens matter
    #[default]
    Other,
    /// playing a match: the bottom screen only holds the minimap and the items
    Match,
    /// the results after a match
    Results,
}

/// the cockpit's map unit and its texture, when the minimap is up
fn cockpit_map(mem: &mut mem::Mem) -> Option<(u32, u32, u32)> {
    let cockpit = mem.ptr(S_ID_COCKPIT)?;
    let sub = mem.ptr(cockpit + 0x28)?;
    let map = mem.ptr(sub + 0x188)?;
    (mem.u32(map + 0x158)? & 1 != 0).then_some(())?;
    let texture = mem.ptr(map + 0x180)?;
    (mem.u32(texture + 0x58)? & 1 != 0).then_some(())?;
    Some((cockpit, map, texture))
}

pub fn screen(system: &mut crate::System) -> Screen {
    let mut mem = mem::Mem(system);
    let results = mem
        .ptr(S_GAME_AREA)
        .and_then(|area| mem.ptr(area + 0x3828))
        .and_then(|scene| mem.u32(scene))
        .is_some_and(|vtable| vtable == RESULT_SCENE_VTABLE);
    if results {
        return Screen::Results;
    }
    let Some((cockpit, _, _)) = cockpit_map(&mut mem) else { return Screen::Other };
    let paused = mem.ptr(cockpit + 0x3C).and_then(|pause| mem.u32(pause + 0x158)).is_some_and(|flags| flags & 1 != 0);
    if paused { Screen::Other } else { Screen::Match }
}

/// a match as the game keeps it (sMission), what the replays list and leaderboards go by
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MatchInfo {
    /// mMissionID, ((level - 1) << 8) | (number - 1)
    pub mission: u32,
    /// the stage the minimap shows (stage_name_00 to 11 in the game's text)
    pub stage: Option<u32>,
    /// the player's class, uPl<name>
    pub character: String,
    /// mScore: a combo's points come in when it ends, and as the results show the game adds 1000 for each second left
    pub score: u32,
    /// enemies routed, the number the results screen shows
    pub kills: u32,
    pub max_combo: u32,
    /// seconds left, and gone by
    pub time_left: f32,
    pub elapsed: f32,
}

impl MatchInfo {
    /// the match a frame on. its clock runs on a bit once it's decided, by time or the last enemy, while the time left
    /// stands: that part isn't counted. the player's object can be gone for a moment, its character stays
    pub fn go_on(&mut self, now: MatchInfo) {
        let elapsed = if self.elapsed > 0.0 && now.elapsed >= self.elapsed && now.time_left == self.time_left { self.elapsed } else { now.elapsed };
        let character = if now.character.is_empty() { std::mem::take(&mut self.character) } else { now.character.clone() };
        *self = MatchInfo { elapsed, character, stage: now.stage.or(self.stage), ..now };
    }

    /// takes in the numbers the results screen ends on, the rest of the match's info stays as it was while playing
    pub fn end_on(&mut self, results: Option<&MatchInfo>) {
        if let Some(results) = results.filter(|results| results.score >= self.score) {
            self.score = results.score;
            self.kills = self.kills.max(results.kills);
            self.max_combo = self.max_combo.max(results.max_combo);
        }
    }
}

/// the match being played, none outside one
pub fn match_info(system: &mut crate::System) -> Option<MatchInfo> {
    let mut mem = mem::Mem(system);
    let mission = mem.ptr(S_MISSION)?;
    let stage = cockpit_map(&mut mem).and_then(|(_, map, _)| mem.u32(map + 0x17C)).filter(|&stage| stage <= 15);
    let character = local_player(&mut mem).and_then(|player| mem.class_name(player)).unwrap_or_default();
    Some(MatchInfo {
        mission: mem.u32(mission + 0x18)?,
        stage,
        character,
        score: mem.u32(mission + 0x7C)?,
        kills: enemies_routed(&mut mem).unwrap_or(0),
        max_combo: mem.u32(mission + 0x90)?,
        time_left: mem.f32(mission + 0x68)?,
        elapsed: mem.f32(mission + 0x64)?,
    })
}

/// the records' kill counters (cKillCount::cDeath, one per kind of enemy): the results screen asks for this kind,
/// which is any enemy
const S_RECORD: u32 = 0x008D_58BC;
const ANY_ENEMY: u32 = 0x008D_9428;

fn enemies_routed(mem: &mut mem::Mem) -> Option<u32> {
    let counters = mem.ptr(S_RECORD)? + 0x1C;
    let count = mem.u32(counters + 0x08)?.min(64);
    let list = mem.ptr(counters + 0x14)?;
    for index in 0..count {
        let counter = mem.ptr(list + index * 4)?;
        if mem.u32(counter + 0x04)? == ANY_ENEMY {
            return mem.u32(counter + 0x0C);
        }
    }
    None
}

/// what the player took into the match
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loadout {
    /// 0 to 8, the archives' weaponset00 to 08
    pub weapon_set: u32,
    /// each a skill's number (skill_name_00 on, -1 for an empty place) and its level, 0 to 2
    pub skills: [(i8, u32); 3],
}

const S_SKILL: u32 = 0x008D_58A4;

pub fn loadout(system: &mut crate::System) -> Option<Loadout> {
    let mut mem = mem::Mem(system);
    let mission = mem.ptr(S_MISSION)?;
    let weapon_set = mem.u32(mission + 0x24)?;
    let set = mem.ptr(S_SKILL)? + 0x184 + 4;
    let mut skills = [(-1, 0); 3];
    for (index, skill) in skills.iter_mut().enumerate() {
        let at = set + index as u32 * 8;
        *skill = (mem.u32(at)? as i8, mem.u32(at + 4)?);
    }
    Some(Loadout { weapon_set, skills })
}

/// the game's program as it is in memory, for telling whether another state's is the same
pub fn program(system: &mut crate::System) -> Vec<u32> {
    (PROGRAM.start..PROGRAM.end).step_by(4).map(|at| if system.memory.is_readable(at, 4) { system.memory.peek32(at) } else { 0 }).collect()
}

/// its code and constants
const PROGRAM: std::ops::Range<u32> = 0x0010_0000..0x008A_A000;

/// what's wrong w/ a match's start for a leaderboard, none when it's as the game itself starts one. `program` is the
/// game's own, w/ this build's patches (see `program`)
pub fn unfair_start(system: &mut crate::System, program: &[u32]) -> Option<String> {
    let now = self::program(system);
    let changed = now.iter().zip(program).enumerate().filter(|(_, (now, own))| now != own).map(|(index, _)| PROGRAM.start + index as u32 * 4);
    if let Some(at) = changed.into_iter().find(|at| !controls::own_words().any(|own| own == *at)) {
        log::info!("the program differs at {at:08X}");
        return Some("the game's program was changed".into());
    }
    let Some(info) = match_info(system) else { return Some("it doesn't start in a match".into()) };
    if info.elapsed > 1.0 || info.score != 0 || info.kills != 0 || info.max_combo != 0 {
        return Some("it doesn't start at the start of a match".into());
    }
    let mut mem = mem::Mem(system);
    let limit = mem.ptr(S_MISSION).and_then(|mission| mem.any_ptr(mission + 0x58)).and_then(|own| mem.f32(own + 0x64));
    if limit.is_none_or(|limit| info.time_left > limit + 0.01) {
        return Some(format!("the match starts with {:.0} seconds, the mission has {:.0}", info.time_left, limit.unwrap_or(0.0)));
    }
    let Some(player) = local_player(&mut mem) else { return Some("there's no player".into()) };
    let health = [0xCC4, 0xCC8, 0xCCC].map(|at| mem.f32(player + at).unwrap_or(0.0));
    if health != [1000.0; 3] {
        return Some(format!("the character starts with {:.0} of {:.0} health, not 1000", health[0], health[2]));
    }
    None
}

/// a match's pause menu is up
pub fn match_paused(system: &mut crate::System) -> bool {
    let mut mem = mem::Mem(system);
    let Some((cockpit, _, _)) = cockpit_map(&mut mem) else { return false };
    mem.ptr(cockpit + 0x3C).and_then(|pause| mem.u32(pause + 0x158)).is_some_and(|flags| flags & 1 != 0)
}

/// a diagnostic: every character in the player manager's list, its class, the local flag (+0xCC0) and the
/// upper/lower state managers' vtables, and the camera's
pub fn probe_players(system: &mut crate::System) -> String {
    let mut mem = mem::Mem(system);
    let Some(manager) = mem.ptr(S_PLAYER) else { return "no player manager".into() };
    let sentinel = manager + 0x1C;
    let mut text = String::new();
    let mut node = mem.ptr(sentinel + 4);
    for _ in 0..8 {
        let Some(at) = node.filter(|&at| at != sentinel) else { break };
        if let Some(chara) = mem.ptr(at + 0x10) {
            let class = mem.class_name(chara).unwrap_or_default();
            text += &format!(
                "[{chara:08X} {class} local {:?} upper {:08X?} lower {:08X?} pos {:?}] ",
                mem.u8(chara + 0xCC0),
                mem.u32(chara + controls::UPPER_STATES),
                mem.u32(chara + controls::LOWER_STATES),
                mem.vec3(chara + 0x40)
            );
        }
        node = mem.ptr(at + 4);
    }
    if text.is_empty() {
        text = "the player list is empty".into();
    }
    text
}

/// the player on this console
pub fn local_player(mem: &mut mem::Mem) -> Option<u32> {
    let manager = mem.ptr(S_PLAYER)?;
    let sentinel = manager + 0x1C;
    let mut node = mem.ptr(sentinel + 4)?;
    for _ in 0..8 {
        if node == sentinel {
            break;
        }
        if let Some(chara) = mem.ptr(node + 0x10) {
            if mem.u8(chara + 0xCC0) == Some(1) {
                return Some(chara);
            }
        }
        node = mem.ptr(node + 4)?;
    }
    None
}

pub fn player_position(system: &mut crate::System) -> Option<[f32; 3]> {
    let mut mem = mem::Mem(system);
    let player = local_player(&mut mem)?;
    mem.vec3(player + 0x40)
}

/// an enemy on the minimap, in bottom screen pixels (320x240)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dot {
    /// the enemy it stands for
    pub object: u32,
    pub x: f32,
    pub y: f32,
    /// more than a floor above or below the player
    pub other_floor: bool,
}

pub const MINIMAP_CENTER: (f32, f32) = (240.0, 120.0);
pub const MINIMAP_RADIUS: f32 = 69.0;
pub const FLOOR_HEIGHT: f32 = 250.0;

/// the game's world to map conversion (FUN_004ACFB8): a scale for each sign of X and Z
fn map_axis(table: &[f32; 8], value: f32, axis: usize) -> f32 {
    let a = table[axis];
    if a != 0.0 && (a > 0.0) == (value > 0.0) {
        return -(value / (a * 100.0)) * table[4 + axis];
    }
    let b = table[2 + axis];
    if b != 0.0 && (b > 0.0) == (value > 0.0) {
        return -(value / (b * 100.0)) * table[6 + axis];
    }
    0.0
}

/// where the enemies are on the bottom screen's minimap, none when the minimap isn't up
pub fn minimap_dots(system: &mut crate::System) -> Vec<Dot> {
    let mut dots = Vec::new();
    let mut mem = mem::Mem(system);
    let Some((_, map, texture)) = cockpit_map(&mut mem) else { return dots };
    let Some(stage) = mem.u32(map + 0x17C).filter(|&stage| stage <= 15) else { return dots };
    let mut table = [0f32; 8];
    for (i, entry) in table.iter_mut().enumerate() {
        let Some(value) = mem.f32(MAP_TABLE + stage * 0x20 + i as u32 * 4) else { return dots };
        *entry = value;
    }
    let (Some(off_x), Some(off_y), Some(tex_x), Some(tex_y)) =
        (mem.f32(MAP_OFFSET), mem.f32(MAP_OFFSET + 4), mem.f32(texture + 0x90), mem.f32(texture + 0x94))
    else {
        return dots;
    };
    let (player_x, player_y) = (tex_x - off_x, tex_y - off_y);
    let player_height = local_player(&mut mem).and_then(|player| mem.f32(player + 0x44));
    for enemy in enemy_objects(&mut mem) {
        if mem.u32(enemy) == Some(CHICKEN_VTABLE) {
            continue;
        }
        let Some([x, y, z]) = mem.vec3(enemy + 0x40) else { continue };
        let dx = player_x - map_axis(&table, x, 0);
        let dy = player_y - map_axis(&table, z, 1);
        if dx.abs() <= MINIMAP_RADIUS && dy.abs() <= MINIMAP_RADIUS {
            let other_floor = player_height.is_some_and(|height| (y - height).abs() > FLOOR_HEIGHT);
            dots.push(Dot { object: enemy, x: MINIMAP_CENTER.0 + dx, y: MINIMAP_CENTER.1 + dy, other_floor });
        }
    }
    dots
}

/// a starting point the game is about to choose from
#[derive(Clone, Debug, PartialEq)]
pub struct StartPoint {
    pub address: u32,
    pub position: [f32; 3],
    pub yaw: f32,
    pub used: bool,
}

/// the mission's starting points: (mission id, rStartPosition address, points), when it has two or more
pub fn start_points(system: &mut crate::System) -> Option<(u32, u32, Vec<StartPoint>)> {
    let mut mem = mem::Mem(system);
    let mission = mem.ptr(S_MISSION)?;
    let start = mem.any_ptr(mission + 0x60)?;
    let count = mem.u32(start + 0x64).filter(|count| (2..=8).contains(count))?;
    let points = mem.any_ptr(start + 0x70)?;
    let mut out = Vec::new();
    for i in 0..count {
        let address = mem.any_ptr(points + i * 4)?;
        (mem.u32(address)? == POINT_DATA_VTABLE).then_some(())?;
        out.push(StartPoint { address, position: mem.vec3(address + 8)?, yaw: mem.f32(address + 0x28)?, used: mem.u8(address + 0x30)? != 0 });
    }
    let id = mem.u32(mission + 0x18)?;
    Some((id, start, out))
}

/// leaves only the chosen point free, so the game's picker (FUN_005DF580) takes it
pub fn choose_start_point(system: &mut crate::System, points: &[StartPoint], chosen: usize) {
    let mut mem = mem::Mem(system);
    for (i, point) in points.iter().enumerate() {
        if i != chosen {
            mem.write_u8(point.address + 0x30, 1);
        }
    }
}

/// online co-op, where the host picks the points
pub fn in_coop(system: &mut crate::System) -> bool {
    let mut mem = mem::Mem(system);
    mem.ptr(S_NETWORK).and_then(|network| mem.ptr(network + 0x5C)).and_then(|session| mem.u32(session + 0xA10)).is_some_and(|active| active != 0)
}

/// "Mission 2-3" for 0x0102
pub fn mission_name(id: u32) -> String {
    format!("Mission {}-{}", ((id >> 8) & 0xFF) + 1, (id & 0xFF) + 1)
}

/// this update's step in 1/mFps units: 1.0 at 30 updates a second, 0.5 at 60
pub fn delta_step(system: &mut crate::System) -> Option<f32> {
    let mut mem = mem::Mem(system);
    let main = mem.ptr(S_MAIN)?;
    mem.f32(main + 0x5C)
}

/// the match's remaining time in seconds, as the top screen counts it down (sMission+0x68)
pub fn match_timer(system: &mut crate::System) -> Option<f32> {
    let mut mem = mem::Mem(system);
    let mission = mem.ptr(S_MISSION)?;
    mem.f32(mission + 0x68).filter(|time| (0.0..=3600.0).contains(time))
}

/// a research helper: an enemy's state table, each state's class, vtable and first vtable slots
pub fn probe_states(system: &mut crate::System, object: u32) -> String {
    let mut mem = mem::Mem(system);
    let mut text = String::new();
    let Some(manager) = mem.ptr(object + ENEMY_STATE_MANAGER) else { return text };
    let (Some(states), Some(count)) = (mem.ptr(manager + 0x30), mem.u32(manager + 0x34)) else { return text };
    text += &format!("enemy {object:08X} {} vtable {:08X} manager {manager:08X} states {states:08X} count {count}\n", mem.class_name(object).unwrap_or_default(), mem.u32(object).unwrap_or(0));
    for i in 0..count.min(200) {
        let Some(state) = mem.ptr(states + i * 4) else { continue };
        let vtable = mem.u32(state).unwrap_or(0);
        let slots: Vec<String> = (0..14).map(|s| format!("{:08X}", mem.u32(vtable + s * 4).unwrap_or(0))).collect();
        let words: Vec<String> = (1..12).map(|w| format!("{:08X}", mem.u32(state + w * 4).unwrap_or(0))).collect();
        text += &format!("{i:3} {state:08X} {:<34} vt {vtable:08X} [{}] obj [{}]\n", mem.class_name(state).unwrap_or_default(), slots.join(" "), words.join(" "));
    }
    text
}

/// a research helper: the named objects an object points to (or holds) within its first `size` bytes
pub fn probe_members(system: &mut crate::System, object: u32, size: u32) -> String {
    let mut mem = mem::Mem(system);
    let mut text = format!("{object:08X} {}\n", mem.class_name(object).unwrap_or_default());
    for offset in (4..size).step_by(4) {
        let Some(word) = mem.u32(object + offset) else { break };
        // an embedded object: a vtable in .rodata/.data with a getDTI
        if (0x0081_2000..0x008D_6000).contains(&word) {
            if let Some(name) = mem.class_name(object + offset) {
                text += &format!("  +{offset:04X} embedded {name} (vt {word:08X})\n");
                continue;
            }
        }
        if (0x0800_0000..0x1000_0000).contains(&word) && word != object {
            if let Some(name) = mem.class_name(word) {
                text += &format!("  +{offset:04X} -> {word:08X} {name}\n");
            }
        }
    }
    text
}

/// a research helper: every enemy in a state of the given id, with its motion frame, the state's progress words
/// and its stage adjust flags, one line each
pub fn probe_in_state(system: &mut crate::System, state_id: u32) -> String {
    let list = enemies(system);
    let mut mem = mem::Mem(system);
    let mut text = String::new();
    for enemy in list.iter().filter(|enemy| enemy.state == Some(state_id)) {
        let o = enemy.object;
        let frame = mem.f32(o + 0x2C4).unwrap_or(-1.0);
        let manager = mem.ptr(o + ENEMY_STATE_MANAGER).unwrap_or(0);
        let state = mem.ptr(manager + 0x30).and_then(|states| mem.ptr(states + state_id * 4)).unwrap_or(0);
        let words: Vec<String> = (0x10..0x6C).step_by(4).map(|w| format!("{:.3}", mem.f32(state + w).unwrap_or(f32::NAN))).collect();
        let adjust = mem.ptr(o + 0xCF8).unwrap_or(0);
        text += &format!(
            "{o:08X} {} motion#{:04X} prev {:.2} seq {:08X} pseq {:08X} pos {:.1} {:.1} {:.1} motion {:.2} adj4 {} adj74 {:08X} step {:.2} st[{}]\n",
            enemy.class, mem.u16(o + 0x27C).unwrap_or(0), mem.f32(o + 0x2C8).unwrap_or(-1.0), mem.u32(o + 0x380).unwrap_or(0), mem.u32(o + 0x390).unwrap_or(0),
            enemy.position[0], enemy.position[1], enemy.position[2], frame,
            mem.u8(adjust + 4).unwrap_or(9), mem.u32(adjust + 0x74).unwrap_or(0), mem.f32(o + 0x14).unwrap_or(0.0), words.join(" ")
        );
    }
    text
}

/// a research helper: words of an object as hex and float
pub fn probe_words(system: &mut crate::System, object: u32, from: u32, to: u32) -> String {
    let mut mem = mem::Mem(system);
    let mut text = String::new();
    for offset in (from..to).step_by(4) {
        let word = mem.u32(object + offset).unwrap_or(0);
        text += &format!("  +{offset:04X} {word:08X} {:.3}\n", f32::from_bits(word));
    }
    text
}

/// the local player's object
pub fn player_object(system: &mut crate::System) -> Option<u32> {
    let mut mem = mem::Mem(system);
    local_player(&mut mem)
}

/// a research helper: the player's health (+0xCC4, +0xCC8 its shown copy, +0xCCC the most), put back to full;
/// returns the damage taken since it was full
pub fn refill_player(system: &mut crate::System) -> Option<f32> {
    let mut mem = mem::Mem(system);
    let player = local_player(&mut mem)?;
    let hp = mem.f32(player + 0xCC4)?;
    let max = mem.f32(player + 0xCCC)?;
    use zakuro_cpu::Bus;
    if hp < max {
        mem.0.memory.write32(player + 0xCC4, max.to_bits());
        mem.0.memory.write32(player + 0xCC8, max.to_bits());
    }
    // the match clock stays at 2'50" so the match never ends
    if let Some(mission) = mem.ptr(S_MISSION) {
        mem.0.memory.write32(mission + 0x68, 170.0f32.to_bits());
    }
    Some(max - hp)
}

/// a research helper: the player's state managers (embedded cCharaStateManager objects) and their current states' names
pub fn probe_player_states(system: &mut crate::System) -> String {
    let mut mem = mem::Mem(system);
    let Some(player) = local_player(&mut mem) else { return String::new() };
    let mut text = String::new();
    for offset in (0..0x2000).step_by(4) {
        if mem.u32(player + offset) == Some(STATE_MANAGER_VTABLE) {
            let manager = player + offset;
            let now = mem.u32(manager + 0x3C).unwrap_or(0);
            let name = mem.ptr(manager + 0x30).and_then(|states| mem.ptr(states + now.min(500) * 4)).and_then(|state| mem.class_name(state)).unwrap_or_default();
            text += &format!(" +{offset:X}:{now}:{name}");
        }
    }
    text
}

/// a research helper: the state table of an embedded state manager at object+offset
pub fn probe_manager_table(system: &mut crate::System, manager: u32) -> String {
    let mut mem = mem::Mem(system);
    let mut text = String::new();
    let (Some(states), Some(count)) = (mem.ptr(manager + 0x30), mem.u32(manager + 0x34)) else { return text };
    for i in 0..count.min(200) {
        let state = mem.ptr(states + i * 4).unwrap_or(0);
        text += &format!("{i:3} {:08X} {}\n", mem.u32(state).unwrap_or(0), mem.class_name(state).unwrap_or_default());
    }
    text
}

/// a file of the game's RomFS by its path (folders by '/'), as the cartridge has it
pub fn rom_file(system: &crate::System, path: &str) -> Option<Vec<u8>> {
    let title = system.title.as_ref()?;
    let fs = title.romfs.as_ref()?;
    let mut dir = fs.root().ok()?;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some() {
            dir = fs.subdirs(&dir).into_iter().find(|(_, child)| child.name.eq_ignore_ascii_case(part))?.1;
        } else {
            let file = fs.files(&dir).into_iter().find(|(_, file)| file.name.eq_ignore_ascii_case(part))?.1;
            return title.read_romfs(&file, 0, file.data_size as usize).map(<[u8]>::to_vec);
        }
    }
    None
}
