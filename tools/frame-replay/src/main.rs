//! `frame-replay <recording.zip.xml> [--runs N] [--passes] [--png <file>] [--texture <id>] [--software]`
//! Replays one recorded frame without the game and reports what it costs. `--software` uses Windows' CPU renderer,
//! so the graphics card stays free. This program opens no window and no network connection.
use frame_replay::measure::{self, Runner, median};
use frame_replay::recording::{Error, Recording};
use frame_replay::scene::Scene;
use std::path::PathBuf;
use std::time::Instant;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;

fn main() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    let (mut file, mut runs, mut by_pass, mut png, mut texture, mut software) = (None, 30, false, None, None, false);
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--runs" => runs = value()?.parse()?,
            "--passes" => by_pass = true,
            "--png" => png = Some(PathBuf::from(value()?)),
            "--texture" => texture = Some(value()?.parse()?),
            "--software" => software = true,
            _ if a.starts_with("--") => return Err(format!("unknown option {a}").into()),
            _ => file = Some(PathBuf::from(a)),
        }
    }
    let file = file.ok_or("usage: frame-replay <recording.zip.xml> [--runs N] [--passes] [--png <file>] [--texture <id>] [--software]")?;
    let t = Instant::now();
    let rec = Recording::load(&file)?;
    let read = t.elapsed();
    let (mut dev, kind) = (None, if software { D3D_DRIVER_TYPE_WARP } else { D3D_DRIVER_TYPE_HARDWARE });
    unsafe {
        D3D11CreateDevice(None, kind, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), Some(&[D3D_FEATURE_LEVEL_11_0]), D3D11_SDK_VERSION, Some(&mut dev), None, None)?
    };
    let scene = unsafe { Scene::build(&rec, &dev.ok_or("no graphics device")?)? };
    let draws = scene.calls.iter().filter(|c| c.op.is_draw()).count();
    println!(
        "{} calls, {draws} draws, {} textures and buffers, {} shaders (read {:.1} s, rebuilt {:.1} s)",
        scene.calls.len(),
        scene.objects.textures.len(),
        scene.objects.shaders.len(),
        read.as_secs_f64(),
        (t.elapsed() - read).as_secs_f64()
    );
    if !scene.skipped.is_empty() {
        println!("not replayed: {:?}", scene.skipped);
    }
    let passes = measure::passes(&scene.calls);
    let mut r = Runner::new(&scene, &rec.blobs, passes.len().max(1))?;
    let time = r.time(&scene.calls, runs)?;
    println!("GPU {:.3} ms, CPU issuing {:.3} ms (median of {runs})", median(&time.gpu), median(&time.cpu));
    if by_pass {
        let ms = r.time_passes(&scene.calls, &passes, runs)?;
        let work = r.count(&scene.calls, &passes)?;
        println!("{:>8} {:>6} {:>10} {:>10} {:>11}  pass", "ms", "draws", "vertices", "triangles", "pixels");
        for ((p, ms), w) in passes.iter().zip(&ms).zip(&work) {
            println!("{ms:>8.3} {:>6} {:>10} {:>10} {:>11}  {} [{}..{}]", p.draws, w.vertices, w.triangles, w.pixels, p.name, p.from, p.to);
        }
        println!("{:>8.3} total of passes", ms.iter().sum::<f64>());
    }
    if let Some(png) = png {
        let id = texture.or(scene.screen).ok_or("the recording has no screen; name a --texture")?;
        let (d, px) = r.read(id)?;
        measure::write_png(&png, d.Width, d.Height, &measure::rgb(&d, &px)?)?;
        println!("picture of {id} ({}x{}) -> {}", d.Width, d.Height, png.display());
    }
    Ok(())
}
