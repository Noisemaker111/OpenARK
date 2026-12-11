//! `sigstat <file or folder>`: how vertex inputs are named and whether each ATTRIBUTEn
//! sits in register n, which decides how a backend links vertex buffers to inputs.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (mut vs, mut moved, mut other) = (0, 0, std::collections::BTreeMap::<String, u32>::new());
    dxbc::each_shader([&a[1]], |_, blob| {
        if dxbc::program(blob).map(|p| p.stage) != Some(1) {
            return;
        }
        vs += 1;
        let s = dxbc::sig::read(blob);
        let mut m = false;
        for e in &s.inputs {
            if e.name == "ATTRIBUTE" {
                m |= e.register != e.index;
            } else if e.system_value == 0 {
                *other.entry(e.name.clone()).or_default() += 1;
            }
        }
        moved += m as u32;
    });
    println!("{vs} vertex shaders, {moved} with an ATTRIBUTEn outside register n, other input names {other:?}");
}
