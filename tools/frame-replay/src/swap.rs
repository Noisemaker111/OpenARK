//! One compute shader rewritten: compiled from HLSL, swapped into a recorded frame, and compared with the game's own
//! by the bytes it writes, right after each dispatch, before anything can hide a difference.
use crate::recording::Error;
use crate::measure::{Runner, median};
use crate::ops::{Op, Shader, Stage};
use crate::scene::Call;
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D11::*;
use windows::core::{Interface, PCSTR};

fn bytes(b: &ID3DBlob) -> Vec<u8> {
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()) }.to_vec()
}

/// `cs_5_0` code of the `main` in an HLSL file, the same whatever its line endings; compiled code is taken as it is.
pub fn compile(path: &str) -> Result<Vec<u8>, Error> {
    let mut text = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if text.starts_with(b"DXBC") {
        return Ok(text);
    }
    text.retain(|b| *b != b'\r');
    let (mut code, mut said) = (None, None);
    let done = unsafe {
        D3DCompile(text.as_ptr().cast(), text.len(), PCSTR::null(), None, None, PCSTR(c"main".as_ptr().cast()), PCSTR(c"cs_5_0".as_ptr().cast()), D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &mut code, Some(&mut said))
    };
    match (done, code) {
        (Ok(()), Some(c)) => Ok(bytes(&c)),
        _ => Err(said.map_or("no message".into(), |b| String::from_utf8_lossy(&bytes(&b)).into_owned()).into()),
    }
}

/// A place the shader runs: the dispatch, the texture in `u0`, and what it reads.
struct Site {
    at: usize,
    out: ID3D11Texture2D,
    constants: Vec<Option<ID3D11Buffer>>,
    views: Vec<Option<ID3D11ShaderResourceView>>,
}

fn sites(start: &[Op], calls: &[Call], shader: &Shader) -> Result<Vec<Site>, Error> {
    let (mut on, mut uav, mut constants, mut views) = (false, None, vec![None; 8], vec![None; 16]);
    let mut out = vec![];
    // What the frame starts with counts as set before call 0.
    for (at, op) in start.iter().map(|op| (0, op)).chain(calls.iter().enumerate().map(|(at, c)| (at, &c.op))) {
        match op {
            Op::ClearState => (on, uav) = (false, None),
            Op::Shader(Stage::Cs, s) => on = s.as_ref() == Some(shader),
            Op::CsUavs(0, v, _) => uav = v.first().cloned().flatten(),
            Op::ConstantBuffers(Stage::Cs, from, v) => v.iter().enumerate().for_each(|(i, b)| {
                if let Some(c) = constants.get_mut(*from as usize + i) {
                    *c = b.clone();
                }
            }),
            Op::Views(Stage::Cs, from, v) => v.iter().enumerate().for_each(|(i, b)| {
                if let Some(c) = views.get_mut(*from as usize + i) {
                    *c = b.clone();
                }
            }),
            Op::Dispatch(..) | Op::DispatchIndirect(..) if on => {
                let u: &ID3D11UnorderedAccessView = uav.as_ref().ok_or("the shader writes nothing in u0")?;
                out.push(Site { at, out: unsafe { u.GetResource()?.cast()? }, constants: constants.clone(), views: views.clone() });
            }
            _ => {}
        }
    }
    Ok(out)
}

fn floats(r: &Runner, b: &ID3D11Buffer) -> Result<Vec<f32>, Error> {
    unsafe {
        let (mut d, mut s) = (D3D11_BUFFER_DESC::default(), None);
        b.GetDesc(&mut d);
        (d.Usage, d.BindFlags, d.CPUAccessFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, 0);
        r.scene.device.CreateBuffer(&d, None, Some(&mut s))?;
        let s = s.ok_or("no staging buffer")?;
        r.imm().CopyResource(&s, b);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        r.imm().Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let v = std::slice::from_raw_parts(m.pData.cast::<f32>(), d.ByteWidth as usize / 4).to_vec();
        r.imm().Unmap(&s, 0);
        Ok(v)
    }
}

/// What the shader is given at its first dispatch: its constants and the size of each texture.
pub fn explain(r: &mut Runner, calls: &[Call], shader: &Shader) -> Result<(), Error> {
    let Some(s) = sites(&r.scene.start, calls, shader)?.into_iter().next() else { return Err("this frame never runs that shader".into()) };
    r.run(&calls[..=s.at], &[])?;
    for (i, b) in s.constants.iter().enumerate().filter_map(|(i, b)| Some((i, b.as_ref()?))) {
        for (n, row) in floats(r, b)?.chunks(4).take(64).enumerate() {
            println!("cb{i}[{n}] {row:?}");
        }
    }
    for (i, v) in s.views.iter().enumerate().filter_map(|(i, v)| Some((i, v.as_ref()?))) {
        if let Ok(t) = unsafe { v.GetResource()? }.cast::<ID3D11Texture2D>() {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { t.GetDesc(&mut d) };
            println!("t{i} {}x{} format {} mips {}", d.Width, d.Height, d.Format.0, d.MipLevels);
        }
    }
    Ok(())
}

/// Runs `hash` as recorded and as rewritten in `file`: the bytes each dispatch writes, then the time of the whole frame.
pub fn compare(r: &mut Runner, calls: &[Call], old: &Shader, file: &str, runs: usize) -> Result<(), Error> {
    let (code, mut new) = (compile(file)?, None);
    unsafe { r.scene.device.CreateComputeShader(&code, None, Some(&mut new))? };
    let new = Shader::Cs(new.ok_or("no shader")?);
    let swapped: Vec<Call> = calls
        .iter()
        .map(|c| match &c.op {
            Op::Shader(Stage::Cs, Some(s)) if s == old => Call { op: Op::Shader(Stage::Cs, Some(new.clone())), ..c.clone() },
            _ => c.clone(),
        })
        .collect();
    let all = sites(&r.scene.start, calls, old)?;
    if all.is_empty() {
        println!("{file}: this frame never runs that shader");
        return Ok(());
    }
    for s in &all {
        let mut wrote = |calls: &[Call]| -> Result<_, Error> {
            r.run(&calls[..=s.at], &[])?;
            r.read_texture(&s.out)
        };
        let ((d, a), (_, b), (_, again)) = (wrote(calls)?, wrote(&swapped)?, wrote(calls)?);
        let pixel = a.len() / (d.Width * d.Height).max(1) as usize;
        let differ = |x: &[u8], y: &[u8]| x.chunks(pixel).zip(y.chunks(pixel)).filter(|(x, y)| x != y).count();
        println!("{file}: {} of {} pixels written differ ({}x{} format {}; the game's own against itself: {})", differ(&a, &b), d.Width * d.Height, d.Width, d.Height, d.Format.0, differ(&a, &again));
    }
    let marks: Vec<usize> = all.iter().flat_map(|s| [s.at, s.at + 1]).collect();
    let mut alone = |calls: &[Call]| -> Result<f64, Error> {
        let mut v = vec![];
        for _ in 0..runs {
            // Every other gap between marks is one of the dispatches.
            v.push(r.run(calls, &marks)?.1.iter().skip(1).step_by(2).sum::<f64>());
        }
        Ok(median(&v))
    };
    let (a, b) = (alone(calls)?, alone(&swapped)?);
    println!("  the shader itself: {a:.3} -> {b:.3} ms ({:.1}x)", a / b.max(1e-6));
    let [a, b] = r.time_both(calls, &swapped, runs)?;
    println!("  whole frame: GPU {:.3} -> {:.3} ms", median(&a.gpu), median(&b.gpu));
    Ok(())
}
