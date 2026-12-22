//! `frame-replay <recording.zip.xml> [--runs N] [--passes] [--shaders] [--memory] [--png <file>] [--texture <id>]
//! [--waste <out.tsv>] [--explain <hash>] [--swap <hash>=<file.hlsl>]... [--names <shader-names.tsv>] [--try <changes>]... [--software]`
//! `frame-replay --compile <file.hlsl> <file.dxbc>` only compiles. `--swap` (either kind of file) compares a compute shader with a rewrite of it, by the bytes each one writes; `--explain` prints what it is given.
//! Replays one recorded frame without the game and reports what it costs. `--try` times a changed frame
//! against the original, run by run in turn, and says how far the picture moved (see `changes`). `--software` uses Windows' CPU renderer,
//! so the graphics card stays free. `--waste` lists the work that never reaches the picture and times the frame without it. This program opens no window and no network connection.
use frame_replay::changes;
use frame_replay::measure::{self, Runner, median};
use frame_replay::recording::{Error, Recording};
use frame_replay::scene::Scene;
use frame_replay::{swap, waste};
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;

fn main() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    if let [flag, hlsl, out] = &std::env::args().skip(1).collect::<Vec<_>>()[..]
        && flag == "--compile"
    {
        std::fs::write(out, swap::compile(hlsl)?)?;
        return Ok(());
    }
    let (mut file, mut runs, mut by_pass, mut png, mut texture, mut software) = (None, 30, false, None, None, false);
    let (mut tries, mut by_shader, mut memory) = (vec![], false, false);
    let (mut wasted, mut swaps, mut explain) = (None, vec![], None);
    let mut names = std::collections::HashMap::new();
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--runs" => runs = value()?.parse()?,
            "--passes" => by_pass = true,
            "--shaders" => by_shader = true,
            "--memory" => memory = true,
            "--names" => {
                for line in std::fs::read_to_string(value()?)?.lines() {
                    if let Some((hash, name)) = line.split_once('\t') {
                        names.insert(u64::from_str_radix(hash, 16)?, name.to_string());
                    }
                }
            }
            "--try" => tries.push(value()?),
            "--swap" => swaps.push(value()?),
            "--explain" => explain = Some(u64::from_str_radix(&value()?, 16)?),
            "--waste" => wasted = Some(PathBuf::from(value()?)),
            "--png" => png = Some(PathBuf::from(value()?)),
            "--texture" => texture = Some(value()?.parse()?),
            "--software" => software = true,
            _ if a.starts_with("--") => return Err(format!("unknown option {a}").into()),
            _ => file = Some(PathBuf::from(a)),
        }
    }
    let file = file.ok_or_else(|| {
        format!("usage: frame-replay <recording.zip.xml> [--runs N] [--passes] [--shaders] [--memory] [--png <file>] [--texture <id>] [--waste <out.tsv>] [--explain <hash>] [--swap <hash>=<file.hlsl>]... [--names <shader-names.tsv>] [--try <changes>]... [--software]\n{}", changes::HELP)
    })?;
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
    if memory {
        let mut kinds = std::collections::BTreeMap::<_, (usize, u64)>::new();
        for t in scene.objects.textures.values() {
            let (kind, bytes) = measure::size_of_texture(t);
            let e = kinds.entry(kind).or_default();
            *e = (e.0 + 1, e.1 + bytes);
        }
        for (kind, (n, bytes)) in &kinds {
            println!("{:>8.1} MB  {n:>6} {kind}", *bytes as f64 / 1048576.0);
        }
    }
    let base = changes::inline(&scene.start, &scene.calls);
    let passes = measure::passes(&base);
    let name = |h: u64| if h == 0 { String::new() } else { names.get(&h).cloned().unwrap_or_else(|| format!("{h:016x}")) };
    let mut r = Runner::new(&scene, &rec.blobs, passes.len().max(1))?;
    let time = r.time(&base, runs)?;
    println!("GPU {:.3} ms, CPU issuing {:.3} ms (median of {runs})", median(&time.gpu), median(&time.cpu));
    if by_pass {
        let ms = r.time_passes(&base, &passes, runs)?;
        let work = r.count(&base, &passes)?;
        let main = r.main_shaders(&base, &passes);
        println!("{:>4} {:>8} {:>6} {:>10} {:>10} {:>11}  pass", "#", "ms", "draws", "vertices", "triangles", "pixels");
        for (i, ((p, ms), w)) in passes.iter().zip(&ms).zip(&work).enumerate() {
            println!("{i:>4} {ms:>8.3} {:>6} {:>10} {:>10} {:>11}  {} | {} [{}..{}]", p.draws, w.vertices, w.triangles, w.pixels, p.name, name(main[i]), p.from, p.to);
        }
        println!("{:>8.3} total of passes", ms.iter().sum::<f64>());
    }
    if by_shader {
        println!("{:>8} {:>6}  shader (1: clears and copies)", "ms", "calls");
        for (hash, ms, n) in r.time_shaders(&base, runs.min(10))?.into_iter().take(40) {
            println!("{ms:>8.3} {n:>6}  {hash:016x} {}", names.get(&hash).map_or("", |n| n));
        }
    }
    let screen = texture.or(scene.screen);
    if let Some(out) = &wasted {
        let id = screen.ok_or("the recording has no screen; name a --texture")?;
        let mut out = std::io::BufWriter::new(std::fs::File::create(out)?);
        writeln!(out, "call\tpass\tseen\ttriangles\tneedless\tvertex shader\tpixel shader\tindices\tinstances\tvertex buffer")?;
        let all = waste::reach(&mut r, &base)?;
        let gone = waste::needless(&mut r, &base, &passes, id)?;
        let ms = r.time_passes(&base, &passes, runs)?;
        r.skip = (0..base.len()).map(|i| gone.binary_search(&i).is_ok()).collect();
        let left = r.time_passes(&base, &passes, runs);
        r.skip.clear();
        let left = left?;
        println!("{:>4} {:>7} {:>7} {:>6} {:>7} {:>8} {:>10} {:>10}  pass (hidden: no pixel left at the end; needless: same picture without)", "#", "ms", "without", "draws", "hidden", "needless", "triangles", "of hidden");
        for (i, p) in passes.iter().enumerate() {
            let here: Vec<_> = all.iter().filter(|d| (p.from..p.to).contains(&d.at)).collect();
            let hidden: Vec<_> = here.iter().filter(|d| d.seen == 0).collect();
            let needless = gone.iter().filter(|g| (p.from..p.to).contains(g)).count();
            for d in &here {
                let (indices, instances) = base[d.at].op.amount();
                writeln!(out, "{}\t{i}\t{}\t{}\t{}\t{}\t{}\t{indices}\t{instances}\t{:x}", d.at, d.seen, d.triangles, gone.contains(&d.at) as u8, name(d.vs), name(d.ps), d.mesh)?;
            }
            if !here.is_empty() || needless > 0 {
                let (t, h) = (here.iter().map(|d| d.triangles).sum::<u64>(), hidden.iter().map(|d| d.triangles).sum::<u64>());
                println!("{i:>4} {:>7.3} {:>7.3} {:>6} {:>7} {needless:>8} {t:>10} {h:>10}  {}", ms[i], left[i], p.draws, hidden.len(), p.name);
            }
        }
        let hidden: Vec<usize> = all.iter().filter(|d| d.seen == 0).map(|d| d.at).collect();
        for (what, some) in [("hidden draws", &hidden), ("needless work", &gone)] {
            let without: Vec<_> = base.iter().enumerate().filter(|(i, _)| some.binary_search(i).is_err()).map(|(_, c)| c.clone()).collect();
            let [a, b] = r.time_both(&base, &without, runs)?;
            println!(
                "without {} {what}: GPU {:.3} -> {:.3} ms, CPU issuing {:.3} -> {:.3} ms",
                some.len(), median(&a.gpu), median(&b.gpu), median(&a.cpu), median(&b.cpu)
            );
        }
    }
    let shader = |hash: u64| {
        let ids = scene.objects.shader_hash.iter().find(|(_, h)| **h == hash);
        ids.and_then(|(id, _)| scene.objects.shaders.get(id)).ok_or_else(|| format!("no shader {hash:016x} in this frame"))
    };
    if let Some(hash) = explain {
        swap::explain(&mut r, &base, shader(hash)?)?;
    }
    for one in &swaps {
        let (hash, file) = one.split_once('=').ok_or("--swap needs <hash>=<file.hlsl>")?;
        match shader(u64::from_str_radix(hash, 16)?) {
            Ok(old) => swap::compare(&mut r, &base, old, file, runs)?,
            Err(no) => println!("{file}: {no}"),
        }
    }
    for spec in &tries {
        let new = match spec.strip_prefix("unseen:") {
            Some(which) => {
                let which = changes::range(which)?;
                let inside = |at: usize| passes.iter().enumerate().any(|(n, p)| which.contains(&n) && (p.from..p.to).contains(&at));
                let gone: Vec<usize> = waste::reach(&mut r, &base)?.iter().filter(|d| d.seen == 0 && inside(d.at)).map(|d| d.at).collect();
                println!("{} hidden draws left out", gone.len());
                base.iter().enumerate().filter(|(i, _)| gone.binary_search(i).is_err()).map(|(_, c)| c.clone()).collect()
            }
            None => changes::apply(&scene, &base, spec)?,
        };
        let mut pictures = vec![];
        for calls in [&base, &base, &new] {
            r.run(calls, &[calls.len()])?;
            pictures.push(r.read(screen.ok_or("the recording has no screen; name a --texture")?)?);
        }
        let moved = |a: &[u8], b: &[u8]| {
            let (n, most) = a.iter().zip(b).fold((0usize, 0u8), |(n, m), (a, b)| (n + (a != b) as usize, m.max(a.abs_diff(*b))));
            format!("{:.3}% of bytes differ, by at most {most}", n as f64 * 100.0 / a.len().max(1) as f64)
        };
        let [a, b] = r.time_both(&base, &new, runs)?;
        let line = |what: &str, a: &[f64], b: &[f64]| {
            let (a, b) = (median(a), median(b));
            println!("  {what}: {a:.3} -> {b:.3} ms ({:+.3} ms, {:+.1}%)", b - a, (b - a) * 100.0 / a.max(1e-9));
        };
        println!("{spec}: {} -> {} calls", base.len(), new.len());
        line("GPU", &a.gpu, &b.gpu);
        line("CPU issuing", &a.cpu, &b.cpu);
        println!("  picture: {} (the unchanged frame against itself: {})", moved(&pictures[0].1, &pictures[2].1), moved(&pictures[0].1, &pictures[1].1));
    }
    if let Some(png) = png {
        let id = screen.ok_or("the recording has no screen; name a --texture")?;
        let (d, px) = r.read(id)?;
        measure::write_png(&png, d.Width, d.Height, &measure::rgb(&d, &px)?)?;
        println!("picture of {id} ({}x{}) -> {}", d.Width, d.Height, png.display());
    }
    Ok(())
}
