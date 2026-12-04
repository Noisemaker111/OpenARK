//! `spv <file> <hash>`: prints our SPIR-V translation of one shader, disassembled.
fn main() {
    use rspirv::binary::Disassemble;
    let a: Vec<String> = std::env::args().collect();
    let b = std::fs::read(&a[1]).unwrap();
    let mut at = 0;
    while let Some(i) = b[at..].windows(4).position(|w| w == b"DXBC") {
        let s = at + i;
        at = s + 4;
        let Some(len) = dxbc::container_len(&b[s..]) else { continue };
        let blob = &b[s..s + len];
        at = s + len;
        let h = blob.iter().fold(0xcbf29ce484222325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x100000001b3));
        if format!("{h:016x}") != a[2] {
            continue;
        }
        let t = dxbc::spirv::translate(blob).map_err(|e| e.0).unwrap();
        let m = rspirv::dr::load_words(&t.words).unwrap();
        println!("{}", m.disassemble());
        return;
    }
}
