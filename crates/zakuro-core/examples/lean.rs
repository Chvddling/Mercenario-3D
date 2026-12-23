//! `lean rom.3ds start.state out` makes a lean state and checks it goes back whole
use zakuro_core::state::lean;
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let system = zakuro_core::loader::load(&args[1], Default::default()).unwrap();
    let game = lean::GameFiles::of(&system).unwrap();
    let state = std::fs::read(&args[2]).unwrap();
    let start = std::time::Instant::now();
    let (small, stats) = lean::lean(&state, &game, &Default::default()).unwrap();
    println!("{} -> {} bytes, {stats:?}, {:?}", state.len(), small.len(), start.elapsed());
    let start = std::time::Instant::now();
    let whole = lean::whole(&small, &game).unwrap();
    println!("whole again in {:?}, {} bytes, the same: {}", start.elapsed(), whole.len(), whole == state);
    std::fs::write(&args[3], &small).unwrap();
    std::fs::write(format!("{}.whole", args[3]), &whole).unwrap();
}
