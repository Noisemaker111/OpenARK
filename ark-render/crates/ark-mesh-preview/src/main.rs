//! `ark-mesh-preview <species-bp> <out.png> [--colors 1,2,3,4,5,6] [--saddle <item-bp>]
//! [--growth 0..1] [--size WxH] [--yaw deg] [--pitch deg] [--time s]`

use ark_mesh_preview::{Content, Dino, DinoSpec, View};
use std::path::Path;
use std::time::Instant;

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [species, out, rest @ ..] = args.as_slice() else {
        return Err("usage: ark-mesh-preview <species-blueprint> <out.png> [options]".into());
    };
    let mut spec = DinoSpec::new(species);
    let mut view = View::default();
    let mut time = 0.0;
    for pair in rest.chunks(2) {
        let [key, value] = pair else { return Err(format!("{}: needs a value", pair[0])) };
        let number = || value.parse::<f32>().map_err(|e| format!("{key} {value}: {e}"));
        match key.as_str() {
            "--colors" => {
                for (slot, id) in spec.colors.iter_mut().zip(value.split(',')) {
                    *slot = id.parse().map_err(|e| format!("--colors {value}: {e}"))?;
                }
            }
            "--saddle" => spec.saddle = Some(value.clone()),
            "--growth" => spec.growth = number()?,
            "--size" => {
                let (w, h) = value.split_once('x').ok_or("--size WxH")?;
                view.width = w.parse().map_err(|e| format!("--size: {e}"))?;
                view.height = h.parse().map_err(|e| format!("--size: {e}"))?;
            }
            "--yaw" => view.yaw_deg = number()?,
            "--pitch" => view.pitch_deg = number()?,
            "--time" => time = number()?,
            _ => return Err(format!("unknown option {key}")),
        }
    }
    let start = Instant::now();
    let dino = Dino::load(&Content::find()?, &spec)?;
    let loaded = start.elapsed();
    let image = dino.render(time, &view);
    image.write_png(Path::new(out))?;
    let (height, length) = dino.size_m();
    println!(
        "{} {height:.1} m tall, {length:.1} m long, idle {} load {} ms render {} ms",
        dino.name,
        dino.anim_path.as_deref().unwrap_or("none"),
        loaded.as_millis(),
        (start.elapsed() - loaded).as_millis()
    );
    for note in &dino.notes {
        println!("note: {note}");
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ark-mesh-preview: {e}");
        std::process::exit(1);
    }
}
