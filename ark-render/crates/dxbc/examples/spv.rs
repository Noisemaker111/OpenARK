//! `spv <file or folder> <hash> [harness]`: prints our SPIR-V translation of one shader, disassembled.
fn main() {
    use rspirv::binary::Disassemble;
    let a: Vec<String> = std::env::args().collect();
    dxbc::each_shader([&a[1]], |h, blob| {
        if format!("{h:016x}") != a[2] {
            return;
        }
        // A third argument translates the way difftest does (loop guard and output capture).
        let opts = dxbc::spirv::Options { loop_guard: a.get(3).map(|_| 1 << 16), probe: None, capture: a.get(3).is_some(), ..Default::default() };
        let t = dxbc::spirv::translate_with(blob, opts).map_err(|e| e.0).unwrap();
        let m = rspirv::dr::load_words(&t.words).unwrap();
        println!("{}", m.disassemble());
    });
}
