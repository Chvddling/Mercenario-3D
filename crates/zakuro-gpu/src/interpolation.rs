//! frame interpolation, a picture in between each two of a title's own, for titles that draw one every other refresh
//! the draws of a frame get matched w/ the frame b4's by what they draw and how near their places are,
//! and each one that moved gets drawn a second time w/ the float uniforms of its shaders halfway between its own
//! and its match's
//! that draw goes into twins of the buffers it draws into (see the hardware renderer),
//! and the twin of a screen's buffer is the picture in between
//! a draw's matrices are mostly what changes,
//! and halfway between two of them is close to the transform halfway between,
//! for the lil a 30th of a second moves things
//! vertices a title works out afresh every frame move on their own (Mercenaries 3D's laser, w/ the arm holding it),
//! those go halfway from where the frame b4 had them

use std::collections::{HashMap, HashSet};

use crate::registers::*;
use crate::shader::{ShaderUnit, Vec4, FLOAT_UNIFORMS, INPUT_REGISTERS};

/// the vertex shader's float uniforms at a draw
pub(crate) type Uniforms = [Vec4; FLOAT_UNIFORMS];

/// how much a component's move from one frame to the next may differ from its move the frame b4,
/// past that the draw counts as a different one, a jump instead of a move, drawn as is
/// a model in the distance or the camera going on like it went moves like it did however fast,
/// a camera cutting elsewhere, another model taken for this one or a flag kept in a float don't
/// a rotation component turning faster by less than about 30 degrees moves less than half again,
/// a translation less than a quarter of its distance again
/// a matrix may scale (Mercenaries 3D's models are some 370 times as large as their vertices say),
/// so what a rotation component may differ by goes by its row's size, and a translation by how far its matrix's rows move things
const JUMP: f32 = 0.5;
const JUMP_PART: f32 = 0.25;

/// how much of that a draw may differ by from one that's only like it (see Interpolation::like)
const LIKE: f32 = 0.2;

/// how many vertices a draw written afresh every frame may have to get those halfway too,
/// an effect has a few, and they're worked out here instead of on the GPU
const MOST_VERTICES: u32 = 512;

/// how many ways of drawing what's known of them is kept for
const MOST_KEPT: usize = 4096;

/// does a component a texture's coords may read step from one round value to another (64ths),
/// like a sprite's offset into its sheet does, instead of moving like a matrix does
fn steps(before: f32, now: f32) -> bool {
    let round = |value: f32| (value * 64.0).fract() == 0.0;
    round(before) && round(now)
}

/// the numbers of the bits set, from the lowest
fn bits(mut set: u128) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let bit = (set != 0).then(|| set.trailing_zeros() as usize)?;
        set &= set - 1;
        Some(bit)
    })
}

/// how much more a component of a uniform may differ by b4 it jumps, for the matrix it's in
/// half of its row's size for the first three, a quarter of how far the rows around it move things for the last,
/// two rows either way have the rest of its matrix
fn leeway(uniform: usize, component: usize, before: &Uniforms, now: &Uniforms, placed: u128) -> f32 {
    let largest = |values: [&[f32]; 2]| values.into_iter().flatten().fold(0.0f32, |largest, value| largest.max(value.abs()));
    if component < 3 {
        return largest([&before[uniform][..3], &now[uniform][..3]]) * JUMP;
    }
    let around = (uniform.saturating_sub(2)..(uniform + 3).min(FLOAT_UNIFORMS)).filter(|&uniform| placed & (1 << uniform) != 0);
    around.map(|i| largest([&before[i][3..], &now[i][3..]])).fold(0.0, f32::max) * JUMP_PART
}

/// how many draws of the frame b4 drawn the same way a draw's match gets looked for among, around its own place among them
const NEAREST: usize = 32;

/// for how many frames after jumping a draw that jumps again counts as one that keeps jumping instead of a camera cutting elsewhere
/// a sprite's animation stepping every other frame jumps every other frame
const RESTLESS: u8 = 4;

/// the draws of a frame drawn the same way (see key) in the order they came,
/// how far each one's uniforms moved since the frame b4 (zero for one it didn't have),
/// how many frames on a jump still counts as one more of its jumps (see RESTLESS),
/// and which of them a draw of the next frame took for its own
#[derive(Default)]
struct Drawn {
    uniforms: Vec<Uniforms>,
    moves: Vec<Uniforms>,
    restless: Vec<u8>,
    taken: Vec<bool>,
    /// the vertices of the ones written afresh every frame, by their place among them
    vertices: HashMap<usize, Written>,
}

/// a draw's vertices written afresh every frame, as shader inputs, each once,
/// which one each vertex of the draw is when it's indexed, and the uniforms it was drawn w/
pub(crate) struct Written {
    pub(crate) inputs: Vec<[Vec4; INPUT_REGISTERS]>,
    pub(crate) order: Option<Vec<usize>>,
    pub(crate) uniforms: Box<Uniforms>,
}

/// a draw of the frame b4 among those like it (see Interpolation::like),
/// its key, its place among those drawn the same way, its vertex count and its first texture
struct Like {
    key: u64,
    place: usize,
    count: u32,
    texture: u32,
}

/// the draw drawn last, its key and its place among those drawn the same way, the frame b4's it matched,
/// and whether its vertices are written afresh every frame
#[derive(Default)]
struct Last {
    key: u64,
    place: usize,
    from: Option<(u64, usize)>,
    written: bool,
    like: bool,
    inputs: u16,
}

/// what places a draw's vertices, the vertex shader's float uniforms, one bit each (see ShaderUnit::uniforms_feeding),
/// the ones it may read for the textures' coords too apart, and its input registers
/// only those move in between, a texture's offset into a sprite sheet or a flag stay as the frame has them
#[derive(Clone, Copy)]
struct Placing {
    uniforms: u128,
    shared: u128,
    inputs: u16,
}

/// how many draws like a draw one near it gets looked for among
const MOST_LIKE: usize = 64;

/// how far apart the vertex placing uniforms of two draws are
fn distance(before: &Uniforms, now: &Uniforms, placing: u128) -> f32 {
    let apart = |uniform: usize| before[uniform].iter().zip(&now[uniform]).map(|(before, now)| (before - now).abs()).sum::<f32>();
    let total = bits(placing).map(apart).sum::<f32>();
    // NaN as far as anything gets
    if total.is_nan() { f32::INFINITY } else { total }
}

/// the draw of the frame b4, among those drawn the same way and not taken yet,
/// whose vertex placing uniforms are nearest a draw's, around its place among them,
/// the one at its place when that's as near
/// a title can draw a model twice in its own order each frame,
/// Majora's Mask 3D draws the two 3D eyes the other way round every other frame,
/// and in the order they came they'd swap places
fn nearest(drawn: &Drawn, place: usize, now: &Uniforms, placing: u128) -> Option<usize> {
    let distance = |before: &Uniforms| distance(before, now, placing);
    let count = drawn.uniforms.len();
    let around = match count <= NEAREST {
        true => 0..count,
        false => place.saturating_sub(NEAREST / 2)..(place + NEAREST / 2).min(count),
    };
    let own = (place < count && !drawn.taken[place]).then(|| (place, distance(&drawn.uniforms[place])));
    if own.is_some_and(|(_, distance)| distance == 0.0) {
        return own.map(|(place, _)| place);
    }
    let others = around.filter(|&i| i != place && !drawn.taken[i]).map(|i| (i, distance(&drawn.uniforms[i])));
    own.into_iter().chain(others).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

/// how far across the screen a vertex written afresh may go from one frame to the next, in halves of it,
/// past that it's another one, a spark taking the place of one that went out
const FAR: f32 = 0.1;

/// are a draw's vertices, in clip space, near where the frame b4's were on the screen, each of them
/// ones behind the camera are nowhere on it
pub(crate) fn near(before: &[Vec4], now: &[Vec4]) -> bool {
    let place = |clip: &Vec4, i: usize| clip[i] / clip[3];
    before.len() == now.len()
        && before.iter().zip(now).filter(|(before, now)| before[3] > 0.0 && now[3] > 0.0).all(|(before, now)| {
            // NaN is nowhere near
            (0..2).all(|i| (place(before, i) - place(now, i)).abs() <= FAR)
        })
}

/// what frame interpolation keeps of the draws of a frame and the one b4
#[derive(Default)]
pub(crate) struct Interpolation {
    /// the uniforms of the frame b4's draws, by what they drew
    before: HashMap<u64, Drawn>,
    /// this frame's so far
    now: HashMap<u64, Drawn>,
    /// draws whose vertices lie elsewhere from frame to frame, by what else they draw
    /// a title writing them afresh every frame does that into two buffers by turns, one for the GPU to read meanwhile
    /// (Mercenaries 3D's effects and HUD), those match whatever their addresses
    wandering: HashSet<u64>,
    /// the ones the frame b4 drew and this one draws, to tell
    there: HashSet<u64>,
    there_now: HashSet<u64>,
    /// where the wandering ones' vertices were the last two frames they were drawn in,
    /// and the addresses that go by turns, which have what's written afresh every frame
    wandered: HashMap<u64, [u32; 2]>,
    written: HashSet<u32>,
    /// the draws of the frame b4 and this one's by what they're like, the same program over the same arrays,
    /// or any arrays written afresh, however many vertices of them they draw
    /// the draws of an effect whose sparks come and go, or of the part of the ground a shadow falls on, are never quite
    /// the same, but what moves them (mostly the camera) goes on from one to the next
    like: HashMap<u64, Vec<Like>>,
    like_now: HashMap<u64, Vec<Like>>,
    /// what each program runs (see ShaderUnit::running), by its fingerprint and entry point
    running: HashMap<(u64, u32), u64>,
    /// is what's drawn one way flat, like the HUD is, by its key (see draws_flat)
    flat: HashMap<u64, bool>,
    last: Last,
    /// uniforms in between given back, for the next ones instead of allocating
    spare: Option<Box<Uniforms>>,
    /// what each program places its vertices w/, by what the programs run and the registers that say where their outputs go
    placing: HashMap<u64, Placing>,
    /// this frame's counts, see Matches
    draws: u32,
    matched: u32,
    moved: u32,
    jumped: u32,
    jumping: u32,
}

/// how the draws of a frame went (see Interpolation::frame_done)
/// of those the frame b4 had too, the ones that moved, the ones that jumped,
/// and the ones that jumped a few frames b4 too (see RESTLESS),
/// like a batch of sprites sorted fresh every frame or a flipping flag does
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Matches {
    pub draws: u32,
    pub matched: u32,
    pub moved: u32,
    pub jumped: u32,
    pub jumping: u32,
}

impl Matches {
    /// does the picture in between look right
    /// most of the draws were there the frame b4, and few of those that hadn't jumped lately jumped now,
    /// like everything does when the camera cuts somewhere else
    pub fn smooth(&self) -> bool {
        self.moved > 0 && self.matched * 2 >= self.draws && self.jumped * 4 <= self.matched
    }
}

impl Interpolation {
    /// the uniforms halfway between the draw's and those of the frame b4's draw that matches it, to draw it again in between
    /// none when they're the same, it has no match, it jumped, or nothing is drawn in between
    /// the draw's own are kept for the next frame's to match
    /// give the uniforms back once drawn w/
    pub(crate) fn draw(&mut self, registers: &[u32], vertex: &ShaderUnit, geometry: Option<&ShaderUnit>, between: bool) -> Option<Box<Uniforms>> {
        self.draws += 1;
        let mut runs = |unit: &ShaderUnit| *self.running.entry((unit.fingerprint(), unit.entry_point)).or_insert_with(|| unit.running());
        let programs = (runs(vertex), geometry.map(runs));
        let anywhere = key(registers, programs, false);
        self.there_now.insert(anywhere);
        let mut wanders = self.wandering.contains(&anywhere);
        let mut key = key(registers, programs, !wanders);
        if between && !wanders && self.there.contains(&anywhere) && !self.before.contains_key(&key) {
            // it was there, somewhere else. matching it so starts w/ the next frame, which finds this one's by the same key
            self.wandering.insert(anywhere);
            wanders = true;
            key = anywhere;
        }
        debug_assert!(!wanders || key == anywhere);
        let base = registers[REG_ATTRIBUTE_BASE];
        let drawn = self.now.entry(key).or_default();
        drawn.uniforms.push(*vertex.float_uniforms);
        drawn.moves.push([[0.0; 4]; FLOAT_UNIFORMS]);
        drawn.restless.push(0);
        let place = drawn.uniforms.len() - 1;
        if wanders && place == 0 {
            let [last, before] = self.wandered.entry(anywhere).or_insert([base; 2]);
            if base == *before && base != *last {
                self.written.extend([base, *last]);
            }
            (*before, *last) = (*last, base);
        }
        let written = self.written.contains(&base);
        let alike = like(registers, programs, written);
        let (count, texture) = (registers[REG_VERTEX_COUNT], registers[REG_TEXTURE0_ADDRESS]);
        self.like_now.entry(alike).or_default().push(Like { key, place, count, texture });
        self.last = Last { key, place, from: None, written, like: false, inputs: 0 };
        if !between {
            return None;
        }
        let placing = crate::raster::placing_registers(registers).fold(programs_hash(programs), |hash, word| mix(hash, word as u64));
        let placing = *self.placing.entry(placing).or_insert_with(|| {
            let (outputs, coordinates) = crate::raster::placing_outputs(registers, geometry);
            let (uniforms, shared) = vertex.uniforms_feeding(outputs, coordinates);
            Placing { uniforms, shared, inputs: vertex.inputs_feeding(outputs) }
        });
        self.last.inputs = placing.inputs;
        let (placing, shared) = (placing.uniforms, placing.shared);
        let own = &self.now.get(&key)?.uniforms[place];
        let same = self.before.get(&key).and_then(|drawn| nearest(drawn, place, own, placing | shared)).map(|found| (key, found));
        let (from, found) = match same {
            Some(same) => same,
            None => {
                // the nearest among those like it, one w/ as many vertices and the same texture first
                let near = self.like.get(&alike)?.iter().take(MOST_LIKE).filter_map(|like| {
                    let before = self.before.get(&like.key)?.uniforms.get(like.place)?;
                    Some(((like.count != count || like.texture != texture), distance(before, own, placing | shared), (like.key, like.place)))
                });
                near.min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))?.2
            }
        };
        let like = same.is_none();
        self.last.from = Some((from, found));
        self.last.like = like;
        let drawn = self.before.get_mut(&from)?;
        let now = self.now.get_mut(&key)?;
        if !like {
            drawn.taken[found] = true;
        }
        let (before, moved_before, restless) = (&drawn.uniforms[found], &drawn.moves[found], drawn.restless[found]);
        let (now, moved_now, still_restless) = (&now.uniforms[place], &mut now.moves[place], &mut now.restless[place]);
        *still_restless = restless.saturating_sub(1);
        for ((moved, now), before) in moved_now.iter_mut().zip(now).zip(before) {
            *moved = std::array::from_fn(|i| now[i] - before[i]);
        }
        self.matched += !like as u32;
        let placed = placing | shared;
        // a component jumps when its move differs from its move the frame b4 by more than JUMP says
        // (or by that much from standing still, its move the frame b4 can have been a jump itself),
        // way less for a draw that's only like the one b4, NaN and infinity compare false and jump
        let part = if like { LIKE } else { 1.0 };
        let jumps = |uniform: usize, i: usize| {
            let (before_, now_) = (before[uniform][i], now[uniform][i]);
            let change = (now_ - before_ - moved_before[uniform][i]).abs().min((now_ - before_).abs());
            let small = |most: f32| change <= part * most;
            !(small(JUMP) || small(JUMP_PART * before_.abs().max(now_.abs())) || small(leeway(uniform, i, before, now, placed)))
        };
        // what moves, the components that changed of the vertex placing uniforms, except steps of those the coords may read,
        // the uniforms w/ any and those w/ one that jumps, a bit each
        let mut components = [0u8; FLOAT_UNIFORMS];
        let (mut moving, mut jumping) = (0u128, 0u128);
        for uniform in bits(placed) {
            if before[uniform] == now[uniform] {
                continue;
            }
            let may_step = shared & (1 << uniform) != 0;
            for i in 0..4 {
                let (before, now) = (before[uniform][i], now[uniform][i]);
                if before != now && !(may_step && steps(before, now)) {
                    components[uniform] |= 1 << i;
                    moving |= 1 << uniform;
                    jumping |= (jumps(uniform, i) as u128) << uniform;
                }
            }
        }
        if moving == 0 {
            return None;
        }
        // one that only places the vertices and jumps says the draw is another than the one b4
        let mut jumped = jumping & !shared != 0;
        // one the coords may read too moves w/ the rest when its block moves, that is another of them did w/o jumping,
        // it's a row of a matrix turning fast (a bone) or slowing down (the camera),
        // and kept as is it'd tear that matrix (Ultra Moon's limbs and outlines)
        // when most of them jump the whole block is another one tho (a cut, or its bones going in elsewhere)
        // when nothing else there moves it's a flag or a wrap, as the frame has it
        let block_moves = moving & !jumping & shared != 0;
        let (torn, kept) = if block_moves { ((jumping & shared).count_ones(), 0) } else { (0, jumping & shared) };
        jumped |= torn * 2 > moving.count_ones();
        let lerped = moving & !kept != 0;
        if like && (torn > 0 || jumped) {
            // nothing like it after all
            self.last.from = None;
            return None;
        }
        if torn > 0 && !jumped {
            // a limb turning fast in a model that's the same otherwise, no camera cut looks like that
            self.jumping += 1;
            *still_restless = RESTLESS;
        }
        if !jumped && !lerped {
            // what moved jumped, and is as the frame has it
            return None;
        }
        if jumped {
            match restless {
                // sprites mostly go thru a geometry shader, a camera cutting shows in the models
                0 if geometry.is_none() => self.jumped += 1,
                _ => self.jumping += 1,
            }
            *still_restless = RESTLESS;
            return None;
        }
        let mut between = self.spare.take().unwrap_or_else(|| Box::new([[0.0; 4]; FLOAT_UNIFORMS]));
        *between = *now;
        for uniform in bits(moving & !kept) {
            for i in (0..4).filter(|i| components[uniform] & (1 << i) != 0) {
                let (before, now) = (before[uniform][i], now[uniform][i]);
                between[uniform][i] = before + (now - before) * 0.5;
            }
        }
        self.moved += 1;
        Some(between)
    }

    /// are the vertices of the draw drawn last written afresh every frame, few enough of them to move too (see written)
    pub(crate) fn writes_vertices(&self, registers: &[u32]) -> bool {
        self.last.written && registers[REG_VERTEX_COUNT] <= MOST_VERTICES
    }

    /// is the draw drawn last flat, w/ nothing in it a camera moves, when that was found out b4 (see found_flat)
    pub(crate) fn draws_flat(&self) -> Option<bool> {
        self.flat.get(&self.last.key).copied()
    }

    pub(crate) fn found_flat(&mut self, flat: bool) {
        // a title drawing things ever new ways starts it over
        if self.flat.len() >= MOST_KEPT {
            self.flat.clear();
        }
        self.flat.insert(self.last.key, flat);
    }

    /// the input registers that place the vertices of the draw drawn last, one bit each
    pub(crate) fn placing_inputs(&self) -> u16 {
        self.last.inputs
    }

    /// is the draw drawn last matched w/ one that's only like it
    pub(crate) fn only_like(&self) -> bool {
        self.last.like
    }

    /// keeps the vertices of the draw drawn last for the next frame's,
    /// and gives those of the frame b4's draw it matched, when that has as many put together the same way
    pub(crate) fn vertices(&mut self, written: Written) -> Option<(&Written, &Written)> {
        let Last { key, place, from, .. } = self.last;
        let now = &mut self.now.get_mut(&key)?.vertices;
        now.insert(place, written);
        let now = &now[&place];
        let (key, place) = from?;
        let before = self.before.get(&key)?.vertices.get(&place)?;
        (before.inputs.len() == now.inputs.len() && before.order == now.order).then_some((before, now))
    }

    /// takes back the uniforms draw gave
    pub(crate) fn give_back(&mut self, uniforms: Box<Uniforms>) {
        self.spare = Some(uniforms);
    }

    /// the frame's done, its draws are the ones the next frame's match, plus how they matched the frame b4's
    pub(crate) fn frame_done(&mut self) -> Matches {
        let matches = Matches { draws: self.draws, matched: self.matched, moved: self.moved, jumped: self.jumped, jumping: self.jumping };
        std::mem::swap(&mut self.there, &mut self.there_now);
        self.there_now.clear();
        std::mem::swap(&mut self.like, &mut self.like_now);
        self.like_now.retain(|_, draws| {
            let kept = !draws.is_empty();
            draws.clear();
            kept
        });
        let mut older = std::mem::replace(&mut self.before, std::mem::take(&mut self.now));
        for drawn in self.before.values_mut() {
            drawn.taken.clear();
            drawn.taken.resize(drawn.uniforms.len(), false);
        }
        // emptied, w/ the lists of the draws that frame had, the next one mostly draws them too
        older.retain(|_, drawn| {
            let kept = !drawn.uniforms.is_empty();
            drawn.uniforms.clear();
            drawn.moves.clear();
            drawn.restless.clear();
            drawn.vertices.clear();
            kept
        });
        self.now = older;
        (self.draws, self.matched, self.moved, self.jumped, self.jumping) = (0, 0, 0, 0, 0);
        matches
    }
}

/// what a draw draws, the same from frame to frame for a model drawn the same way, its programs,
/// its vertex arrays, their shape alone when it isn't said where they are, the buffers it draws into and its first texture
fn key(registers: &[u32], programs: (u64, Option<u64>), placed: bool) -> u64 {
    let mut hash = programs_hash(programs);
    let arrays = REG_ATTRIBUTE_BASE..=REG_INDEX_ARRAY;
    let others = [
        REG_VERTEX_COUNT,
        REG_VERTEX_OFFSET,
        REG_PRIMITIVE_CONFIG,
        REG_GEOSTAGE_CONFIG,
        REG_COLOR_BUFFER_ADDRESS,
        REG_DEPTH_BUFFER_ADDRESS,
        REG_TEXTURE0_ADDRESS,
    ];
    for register in arrays.chain(others) {
        // the arrays' addresses are offsets from the base, only it moves
        let left_out = !placed && register == REG_ATTRIBUTE_BASE;
        hash = mix(hash, if left_out { 0 } else { registers[register] as u64 });
    }
    // no key of one kind is one of the other
    mix(hash, placed as u64)
}

fn mix(hash: u64, word: u64) -> u64 {
    (hash.rotate_left(5) ^ word).wrapping_mul(0x517C_C1B7_2722_0A95)
}

/// from an odd start, so words of zero still count
fn programs_hash((vertex, geometry): (u64, Option<u64>)) -> u64 {
    let hash = mix(0x9E37_79B9_7F4A_7C15, vertex);
    geometry.map_or(hash, |geometry| mix(mix(hash, 1), geometry))
}

/// what a draw is like (see Interpolation::like), its programs, the buffers it draws into and its vertex arrays,
/// their shape alone when they're written afresh, not how many vertices of them it draws nor w/ which texture
fn like(registers: &[u32], programs: (u64, Option<u64>), written: bool) -> u64 {
    let mut hash = programs_hash(programs);
    for register in [REG_ATTRIBUTE_FORMAT_LOW, REG_ATTRIBUTE_FORMAT_HIGH, REG_GEOSTAGE_CONFIG, REG_COLOR_BUFFER_ADDRESS, REG_DEPTH_BUFFER_ADDRESS] {
        hash = mix(hash, registers[register] as u64);
    }
    for loader in 0..REG_ATTRIBUTE_LOADER_COUNT {
        let at = REG_ATTRIBUTE_LOADER + loader * REG_ATTRIBUTE_LOADER_STRIDE;
        let offset = if written { 0 } else { registers[at] };
        hash = [offset, registers[at + 1], registers[at + 2]].iter().fold(hash, |hash, &word| mix(hash, word as u64));
    }
    mix(hash, if written { 0 } else { 1 << 32 | registers[REG_ATTRIBUTE_BASE] as u64 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registers(vertices: u32) -> Vec<u32> {
        let mut registers = vec![0; 0x300];
        registers[REG_VERTEX_COUNT] = vertices;
        registers
    }

    fn unit(x: f32) -> ShaderUnit {
        let mut unit = ShaderUnit::new();
        unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
        unit.float_uniforms[1] = [0.0, 1.0, 0.0, 2.0];
        unit
    }

    /// a draw that moved between two frames gets drawn in between halfway,
    /// one that stayed or is new isn't drawn again, and draws of the same model match in the order they come
    #[test]
    fn draws_match_the_frame_before_in_order() {
        let mut interpolation = Interpolation::default();
        assert!(interpolation.draw(&registers(3), &unit(0.0), None, true).is_none(), "nothing before");
        assert!(interpolation.draw(&registers(3), &unit(4.0), None, true).is_none());
        assert!(interpolation.draw(&registers(6), &unit(1.0), None, true).is_none());
        let first = interpolation.frame_done();
        assert_eq!(first, Matches { draws: 3, matched: 0, moved: 0, jumped: 0, jumping: 0 });
        assert!(!first.smooth());

        let between = interpolation.draw(&registers(3), &unit(0.5), None, true).expect("moved");
        assert_eq!(between[0], [1.0, 0.0, 0.0, 0.25]);
        assert_eq!(between[1], [0.0, 1.0, 0.0, 2.0]);
        interpolation.give_back(between);
        let between = interpolation.draw(&registers(3), &unit(4.2), None, true).expect("the second matches the second");
        assert!((between[0][3] - 4.1).abs() < 1e-6);
        interpolation.give_back(between);
        assert!(interpolation.draw(&registers(6), &unit(1.0), None, true).is_none(), "stayed");
        assert!(interpolation.draw(&registers(9), &unit(1.0), None, true).is_none(), "new");
        let second = interpolation.frame_done();
        assert_eq!(second, Matches { draws: 4, matched: 3, moved: 2, jumped: 0, jumping: 0 });
        assert!(second.smooth());
    }

    /// vertices written into two buffers by turns still match, from the third frame on,
    /// and models that only differ in where their vertices are stay apart
    #[test]
    fn draws_match_thru_two_buffers_by_turns() {
        let mut interpolation = Interpolation::default();
        let at = |base: u32| {
            let mut registers = registers(3);
            registers[REG_ATTRIBUTE_BASE] = base;
            registers
        };
        let mut moved = Vec::new();
        for frame in 0..6u32 {
            let x = frame as f32 * 0.1;
            let effect = interpolation.draw(&at(100 + frame % 2), &unit(x), None, true);
            moved.push(effect.as_ref().map(|between| (between[0][3] * 100.0).round()));
            effect.into_iter().for_each(|between| interpolation.give_back(between));
            interpolation.frame_done();
        }
        assert_eq!(moved, [None, None, Some(15.0), Some(25.0), Some(35.0), Some(45.0)]);
        let mut interpolation = Interpolation::default();
        for frame in 0..3u32 {
            for model in [200, 300] {
                let x = model as f32 + frame as f32 * 0.1;
                if let Some(between) = interpolation.draw(&at(model), &unit(x), None, true) {
                    assert!((between[0][3] - (x - 0.05)).abs() < 1e-3);
                    interpolation.give_back(between);
                }
            }
            interpolation.frame_done();
        }
        assert!(interpolation.wandering.is_empty());
    }

    /// a uniform the coords may read too that jumps is as the frame has it,
    /// while what only places the vertices moves, and the draw doesn't count as a jump
    #[test]
    fn a_shared_uniform_that_jumps_stays_as_the_frame_has_it() {
        // o0.x = c0 . v0, o0.y = c[a0.x + 20] . v0, o2 = c[a0.x + 20]
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x20 << 12);
        program.program[1] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12) | 1;
        program.program[2] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[3] = 0x22 << 26;
        program.descriptors[0] = 0x8 | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.descriptors[1] = 0x4 | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32, shared: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            unit.float_uniforms[20] = [shared, 0.0, 0.0, 0.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        for (x, shared) in [(0.0, 0.3), (0.1, 5.0)] {
            if let Some(between) = interpolation.draw(&registers, &at(x, shared), None, true) {
                interpolation.give_back(between);
            }
            interpolation.frame_done();
        }
        let between = interpolation.draw(&registers, &at(0.2, -5.0), None, true).expect("its place moved");
        assert!((between[0][3] - 0.15).abs() < 1e-6);
        assert_eq!(between[20][0], -5.0, "the shared one as the frame has it");
        interpolation.give_back(between);
        assert_eq!(interpolation.frame_done().jumped, 0);
        assert!(interpolation.draw(&registers, &at(0.2, 6.0), None, true).is_none(), "only the shared one changed, and jumped");
    }

    /// a model going on like it went moves in between however fast, thru zero too, once it's moved a frame, its first move that fast jumps
    #[test]
    fn going_on_as_before_moves_however_fast() {
        let mut interpolation = Interpolation::default();
        let mut moved = Vec::new();
        for x in [-16.3, -5.7, 5.1, 16.2, 27.5] {
            let between = interpolation.draw(&registers(3), &unit(x), None, true);
            moved.push(between.is_some());
            if let Some(between) = between {
                interpolation.give_back(between);
            }
            interpolation.frame_done();
        }
        assert_eq!(moved, [false, false, true, true, true], "nothing before, then the first move jumps");
    }

    /// a shared row that jumps while the rest of its block moves (a bone turning fast, Ultra Moon's limbs) moves w/ it,
    /// halfway like the other rows of its matrix instead of as the frame has it, and the draw counts as one that keeps jumping
    #[test]
    fn a_shared_row_that_jumps_moves_with_its_block() {
        // o0 = c[a0.x + 20] . v0, o2 = c[a0.x + 20], so c20 and up are shared
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        // a bone, rows c20 and c21 turn steadily, c22 turns slow then fast (none of them round, see steps)
        let at = |t: f32, turn: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[20] = [0.9, 0.1 * t, -0.3, 10.1 + 1.3 * t];
            unit.float_uniforms[21] = [0.1 * t, 0.95, 0.2, 5.0];
            unit.float_uniforms[22] = [0.3, -0.2, turn, 7.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        for (t, turn) in [(0.0, 0.8), (1.0, 0.75)] {
            if let Some(between) = interpolation.draw(&registers, &at(t, turn), None, true) {
                interpolation.give_back(between);
            }
            interpolation.frame_done();
        }
        let between = interpolation.draw(&registers, &at(2.0, -0.6), None, true).expect("the bone moved");
        assert!((between[20][3] - 12.05).abs() < 1e-5, "the steady rows halfway");
        assert!((between[22][2] - 0.075).abs() < 1e-6, "the row that jumped halfway too, not as the frame has it");
        interpolation.give_back(between);
        let matches = interpolation.frame_done();
        assert_eq!((matches.jumped, matches.jumping), (0, 1), "and it says nothing of the camera");
    }

    /// a block most rows of which jump isn't the one the frame b4 had, a model's bones may go into other rows,
    /// halfway between two of them is no bone
    #[test]
    fn a_block_that_mostly_jumps_is_another() {
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |shift: usize, t: f32| {
            let mut unit = program.clone();
            let rows = [[0.99, 0.1, 0.03 + t, 1.3], [0.11, -0.97, 0.2 + t, 2.3], [0.13, 0.2, 0.93 + t, -30.7]];
            for (i, row) in rows.into_iter().enumerate() {
                unit.float_uniforms[20 + shift + i] = row;
            }
            // one that stays where it is
            unit.float_uniforms[40] = [0.31, 0.2 + t, 0.3, 4.1];
            unit
        };
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers, &at(0, 0.0), None, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers, &at(0, 0.011), None, true).expect("moved");
        interpolation.give_back(between);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(1, 0.022), None, true).is_none(), "a row further on");
        assert_eq!(interpolation.frame_done().jumped, 1);
    }

    /// a draw that jumps frame after frame (a batch of sprites sorted fresh each frame) gets drawn as is and
    /// counts apart, the frame's still smooth for the rest of its draws
    /// one that jumps after moving counts as a jump
    #[test]
    fn draws_that_keep_jumping_count_apart() {
        let mut interpolation = Interpolation::default();
        let mut frame = |batch: f32, model: f32| {
            let batch = interpolation.draw(&registers(3), &unit(batch), None, true);
            let model = interpolation.draw(&registers(4), &unit(model), None, true);
            for between in [batch, model].into_iter().flatten() {
                interpolation.give_back(between);
            }
            interpolation.frame_done()
        };
        frame(0.0, 0.0);
        frame(5.0, 0.1);
        assert_eq!(frame(-5.0, 0.2), Matches { draws: 2, matched: 2, moved: 1, jumped: 0, jumping: 1 });
        let matches = frame(5.0, 0.3);
        assert!(matches.smooth() && matches.jumping == 1);
        assert_eq!(frame(-5.0, 9.0).jumped, 1, "the model jumped after moving");
        // an animation stepping every other frame
        let mut interpolation = Interpolation::default();
        let jumps: Vec<(u32, u32)> = [0.0, 0.0, 5.0, 5.0, 10.0, 10.0, 15.0]
            .into_iter()
            .map(|x| {
                if let Some(between) = interpolation.draw(&registers(3), &unit(x), None, true) {
                    interpolation.give_back(between);
                }
                let matches = interpolation.frame_done();
                (matches.jumped, matches.jumping)
            })
            .collect();
        assert_eq!(jumps, [(0, 0), (0, 0), (1, 0), (0, 0), (0, 1), (0, 0), (0, 1)]);
    }

    /// a model drawn twice (the two 3D eyes) in the other order the next frame matches the draw nearest it, not the one in its place
    #[test]
    fn draws_drawn_the_other_way_round_match_the_nearest() {
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers(3), &unit(-3.7), None, true);
        interpolation.draw(&registers(3), &unit(3.7), None, true);
        interpolation.frame_done();
        let right = interpolation.draw(&registers(3), &unit(3.8), None, true).expect("the right eye");
        assert!((right[0][3] - 3.75).abs() < 1e-6);
        interpolation.give_back(right);
        let left = interpolation.draw(&registers(3), &unit(-3.6), None, true).expect("the left eye");
        assert!((left[0][3] + 3.65).abs() < 1e-6);
        interpolation.give_back(left);
        assert_eq!(interpolation.frame_done(), Matches { draws: 2, matched: 2, moved: 2, jumped: 0, jumping: 0 });
    }

    /// a draw whose uniforms jump, like a matrix does when the camera cuts or a flag kept in a float flips,
    /// gets drawn as is, and a frame where most of them jump isn't smooth
    #[test]
    fn jumps_are_not_drawn_in_between() {
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers(3), &unit(100.0), None, true);
        interpolation.draw(&registers(4), &unit(0.0), None, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers(3), &unit(120.0), None, true).expect("a fifth of its distance");
        interpolation.give_back(between);
        assert!(interpolation.draw(&registers(4), &unit(1.0), None, true).is_none(), "a flag flipped");
        let matches = interpolation.frame_done();
        assert_eq!(matches, Matches { draws: 2, matched: 2, moved: 1, jumped: 1, jumping: 0 });
        assert!(!matches.smooth());
        interpolation.draw(&registers(3), &unit(200.0), None, true);
        assert_eq!(interpolation.frame_done().jumped, 1, "five sixths of its distance");
    }

    /// a draw thru a geometry shader moves like the others and never matches one w/o it
    #[test]
    fn geometry_shaders_draw_apart() {
        let mut interpolation = Interpolation::default();
        let geometry = unit(0.0);
        interpolation.draw(&registers(3), &unit(0.0), Some(&geometry), true);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers(3), &unit(0.2), None, true).is_none(), "no geometry stage");
        let between = interpolation.draw(&registers(3), &unit(0.2), Some(&geometry), true).expect("moved");
        assert!((between[0][3] - 0.1).abs() < 1e-6);
        interpolation.give_back(between);
        assert_eq!(interpolation.frame_done(), Matches { draws: 2, matched: 1, moved: 1, jumped: 0, jumping: 0 });
    }

    /// what's left in the program memory after a program doesn't make it another one
    #[test]
    fn a_program_is_what_it_runs() {
        let program = |after: u32, descriptor: u32| {
            let mut unit = unit(0.0);
            // o0 = c0 . v0, then its end
            unit.program[0] = (0x02 << 26) | (0x20 << 12);
            unit.program[1] = 0x22 << 26;
            unit.program[2] = after;
            unit.descriptors[0] = descriptor | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
            unit.prepare();
            unit
        };
        let (one, other) = (program(0, 0xF), program((0x13 << 26) | (0x21 << 12), 0xF));
        assert_ne!(one.fingerprint(), other.fingerprint());
        assert_eq!(one.running(), other.running());
        assert_ne!(one.running(), program(0, 0x8).running(), "a descriptor it uses");
    }

    /// a small move after a jump is a move, the jump doesn't say how the next one goes
    #[test]
    fn a_move_after_a_jump_moves() {
        let mut interpolation = Interpolation::default();
        let mut moved = Vec::new();
        for x in [0.0, 50.0, 50.3, 50.6] {
            let between = interpolation.draw(&registers(3), &unit(x), None, true);
            moved.push(between.is_some());
            between.into_iter().for_each(|between| interpolation.give_back(between));
            interpolation.frame_done();
        }
        assert_eq!(moved, [false, false, true, true]);
    }

    /// a rotation in a matrix that scales jumps by its scale, not by what one that doesn't would
    #[test]
    fn a_matrix_that_scales_turns() {
        let at = |angle: f32| {
            let mut unit = unit(0.0);
            let (sin, cos) = (angle.sin() * 370.0, angle.cos() * 370.0);
            unit.float_uniforms[0] = [cos, 0.0, sin, 20.0 + sin];
            unit.float_uniforms[1] = [0.0, 370.0, 0.0, -300.0];
            unit.float_uniforms[2] = [-sin, 0.0, cos, 900.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers(3), &at(0.0), None, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers(3), &at(0.1), None, true).expect("six degrees");
        interpolation.give_back(between);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers(3), &at(1.4), None, true).is_none(), "a cut");
        assert_eq!(interpolation.frame_done().jumped, 1);
    }

    /// an effect whose vertices are written into two buffers by turns moves w/ the camera even as its count changes,
    /// and has its vertices of the frame b4 while it doesn't
    #[test]
    fn effects_move_as_their_vertices_come_and_go() {
        let mut interpolation = Interpolation::default();
        let mut seen = Vec::new();
        for (frame, count) in [3, 3, 3, 3, 5, 6, 6].into_iter().enumerate() {
            let mut registers = registers(count);
            registers[REG_ATTRIBUTE_BASE] = 100 + frame as u32 % 2;
            let x = frame as f32 * 0.05;
            let between = interpolation.draw(&registers, &unit(x), None, true);
            let moved = between.is_some();
            if let Some(between) = between {
                assert!((between[0][3] - (x - 0.025)).abs() < 1e-6);
                interpolation.give_back(between);
            }
            let mut gone = None;
            if interpolation.writes_vertices(&registers) {
                let inputs = vec![[[x; 4]; INPUT_REGISTERS]; count as usize];
                let written = Written { inputs, order: None, uniforms: unit(x).float_uniforms };
                gone = interpolation.vertices(written).map(|(before, now)| now.inputs[0][0][0] - before.inputs[0][0][0]);
            }
            seen.push((moved, gone.is_some_and(|gone| (gone - 0.05).abs() < 1e-6)));
            interpolation.frame_done();
        }
        // it takes four frames to see the buffers go by turns, the one after has other vertices
        assert_eq!(seen, [(false, false), (false, false), (true, false), (true, false), (true, false), (true, false), (true, true)]);
    }

    /// a vertex that went across the screen isn't the same one, one behind the camera says nothing
    #[test]
    fn vertices_far_apart_are_others() {
        assert!(near(&[[1.0, 0.0, 0.0, 10.0]], &[[1.5, 0.0, 0.0, 10.0]]));
        assert!(!near(&[[1.0, 0.0, 0.0, 10.0]], &[[5.0, 0.0, 0.0, 10.0]]));
        assert!(near(&[[1.0, 0.0, 0.0, -1.0]], &[[5.0, 0.0, 0.0, 10.0]]));
        assert!(!near(&[[1.0, 0.0, 0.0, 10.0]], &[]));
    }

    /// only the uniforms that place the vertices move in between,
    /// a texture's offset into a sprite sheet stays as the frame has it, and its jumping doesn't count
    #[test]
    fn only_what_places_the_vertices_moves() {
        // o0 = c0 . v0, o2 = c1, w/ o0 the position and o2 a texture's coords
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x20 << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (0x21 << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32, sprite: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            unit.float_uniforms[1] = [sprite, 0.0, 0.0, 0.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers, &at(0.0, 0.25), None, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers, &at(0.4, 0.5), None, true).expect("moved");
        assert_eq!(between[0], [1.0, 0.0, 0.0, 0.2]);
        assert_eq!(between[1], [0.5, 0.0, 0.0, 0.0], "the next sprite, not half of each");
        interpolation.give_back(between);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.4, 0.75), None, true).is_none(), "only the sprite changed");
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.6, 9.0), None, true).is_some(), "the sprite's jump does not count");
    }

    /// uniforms the coords may read thru an addr register too (a block holding both a sprite's place and its
    /// offset into its sheet) move except for steps between round values, the offsets'
    #[test]
    fn shared_uniforms_move_but_for_round_steps() {
        // o0 = c[a0.x + 20] . v0, o2 = c[a0.x + 20]
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[20] = [1.0, 0.0, 0.0, x];
            unit
        };
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers, &at(0.25), None, true);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.5), None, true).is_none(), "a step between round values");
        interpolation.frame_done();
        interpolation.draw(&registers, &at(0.3), None, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers, &at(0.4), None, true).expect("a move");
        assert!((between[20][3] - 0.35).abs() < 1e-6);
    }
}
