use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Pinned VKD3D-Proton `dxil-spirv` upstream commits (MIT License, API v2.80.0).
const DXIL_SPIRV_REPO: &str = "https://github.com/HansKristian-Work/dxil-spirv.git";
const DXIL_SPIRV_COMMIT: &str = "7ce4a2d2aae92fd4a078c10a59178bafa0668af0";

const DXBC_SPIRV_REPO: &str = "https://github.com/doitsujin/dxbc-spirv.git";
const DXBC_SPIRV_COMMIT: &str = "ffb2ce3d07acbeebcc0599a6de97c6972a5cea4e";

const SPIRV_HEADERS_REPO: &str = "https://github.com/KhronosGroup/SPIRV-Headers.git";
const SPIRV_HEADERS_COMMIT: &str = "f6f78c717057ac7f5f3ea021f3f962aaf9d4da7e";

/// Topological link order (caller before callee) required for GNU ld static linking.
const STATIC_LIBS: &[&str] = &[
    "dxil-spirv-c-static",
    "dxil-converter",
    "spirv-module",
    "glslang-spirv-builder",
    "llvm-bc",
    "bc-decoder",
    "dxbc-spirv",
    "dxil-utils",
    "dxil-debug",
];

fn main() {
    println!("cargo:rerun-if-env-changed=ARK_DXIL_SPIRV_LIB_DIR");
    println!("cargo:rerun-if-env-changed=ARK_DXIL_SPIRV_SRC_DIR");
    println!("cargo:rerun-if-env-changed=CMAKE");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=CXX");

    let target = env::var("TARGET").expect("TARGET not set");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let is_msvc = target.contains("msvc");
    let is_linux = target.contains("linux");
    let is_macos = target.contains("apple-darwin");

    if let Ok(lib_dir) = env::var("ARK_DXIL_SPIRV_LIB_DIR") {
        let lib_path = PathBuf::from(&lib_dir);
        if !lib_path.is_dir() {
            panic!("ARK_DXIL_SPIRV_LIB_DIR does not exist: {}", lib_path.display());
        }
        emit_link_directives(&lib_path, is_msvc, is_linux, is_macos);
        return;
    }

    let src_dir = resolve_or_fetch_source(&out_dir);
    let lib_out_dir = out_dir.join("dxil-spirv-lib");
    let build_dir = out_dir.join("dxil-spirv-build");

    if !all_libs_present(&lib_out_dir, is_msvc) {
        build_dxil_spirv(&src_dir, &build_dir, &lib_out_dir, &target, is_msvc);
    }

    emit_link_directives(&lib_out_dir, is_msvc, is_linux, is_macos);
}

fn lib_filename(name: &str, is_msvc: bool) -> String {
    if is_msvc {
        format!("{name}.lib")
    } else {
        format!("lib{name}.a")
    }
}

fn all_libs_present(dir: &Path, is_msvc: bool) -> bool {
    STATIC_LIBS
        .iter()
        .all(|name| dir.join(lib_filename(name, is_msvc)).is_file())
}

fn resolve_or_fetch_source(out_dir: &Path) -> PathBuf {
    if let Ok(custom) = env::var("ARK_DXIL_SPIRV_SRC_DIR") {
        let p = PathBuf::from(custom);
        assert!(
            p.join("CMakeLists.txt").is_file(),
            "ARK_DXIL_SPIRV_SRC_DIR does not contain CMakeLists.txt: {}",
            p.display()
        );
        return p;
    }

    // Place fetched source in a shared directory under the target root so rebuilds never re-clone.
    let cache_root = env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            // Walk up from OUT_DIR (`<target>/<profile>/build/<pkg>/out`) to `<target>`.
            out_dir
                .ancestors()
                .nth(4)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| out_dir.to_path_buf())
        });
    let src_dir = cache_root.join(format!("dxil-spirv-src-{}", &DXIL_SPIRV_COMMIT[..12]));
    let ready_marker = src_dir.join(".ark-dxil-spirv-ready");

    if ready_marker.is_file() {
        return src_dir;
    }

    fs::create_dir_all(&cache_root).expect("failed to create cache root");
    let staging = cache_root.join(format!(
        "dxil-spirv-staging-{}-{}",
        &DXIL_SPIRV_COMMIT[..8],
        std::process::id()
    ));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }

    git_fetch_pinned(DXIL_SPIRV_REPO, DXIL_SPIRV_COMMIT, &staging);
    git_fetch_pinned(
        DXBC_SPIRV_REPO,
        DXBC_SPIRV_COMMIT,
        &staging.join("subprojects").join("dxbc-spirv"),
    );
    git_fetch_pinned(
        SPIRV_HEADERS_REPO,
        SPIRV_HEADERS_COMMIT,
        &staging.join("third_party").join("spirv-headers"),
    );

    fs::write(&ready_marker_path(&staging), DXIL_SPIRV_COMMIT)
        .expect("failed to write staging ready marker");

    // Atomic move into shared cache dir (tolerate a concurrent build winning the race).
    if fs::rename(&staging, &src_dir).is_err() {
        if ready_marker.is_file() {
            let _ = fs::remove_dir_all(&staging);
        } else {
            let _ = fs::remove_dir_all(&src_dir);
            fs::rename(&staging, &src_dir)
                .expect("failed to move staged dxil-spirv checkout into cache");
        }
    }

    src_dir
}

fn ready_marker_path(dir: &Path) -> PathBuf {
    dir.join(".ark-dxil-spirv-ready")
}

fn git_fetch_pinned(repo: &str, commit: &str, dest: &Path) {
    if dest.exists() {
        let _ = fs::remove_dir_all(dest);
    }
    fs::create_dir_all(dest).expect("failed to create git dest dir");

    run_checked(Command::new("git").arg("init").arg("-q").current_dir(dest), "git init");
    run_checked(
        Command::new("git")
            .args(["remote", "add", "origin", repo])
            .current_dir(dest),
        "git remote add",
    );
    run_checked(
        Command::new("git")
            .args(["fetch", "--depth", "1", "origin", commit])
            .current_dir(dest),
        &format!("git fetch {repo}@{commit}"),
    );
    run_checked(
        Command::new("git")
            .args(["checkout", "-q", "FETCH_HEAD"])
            .current_dir(dest),
        "git checkout FETCH_HEAD",
    );
}

fn build_dxil_spirv(
    src_dir: &Path,
    build_dir: &Path,
    lib_out_dir: &Path,
    target: &str,
    is_msvc: bool,
) {
    if build_dir.join("CMakeCache.txt").is_file() {
        let _ = fs::remove_dir_all(build_dir);
    }
    fs::create_dir_all(build_dir).expect("failed to create cmake build dir");
    fs::create_dir_all(lib_out_dir).expect("failed to create lib output dir");

    let cmake_bin = env::var("CMAKE").unwrap_or_else(|_| "cmake".to_string());
    let mut cfg = Command::new(&cmake_bin);
    cfg.arg("-S")
        .arg(src_dir)
        .arg("-B")
        .arg(build_dir)
        .arg("-DCMAKE_BUILD_TYPE=Release")
        .arg("-DDXIL_SPIRV_CLI=OFF")
        .arg("-DDXIL_SPIRV_NATIVE_LLVM=OFF");

    let host = env::var("HOST").unwrap_or_default();
    let cross_to_msvc = is_msvc && !host.contains("windows");

    if has_tool("ninja") {
        cfg.arg("-G").arg("Ninja");
    }

    if cross_to_msvc {
        // Support `cargo-xwin` cross-compilation from Linux -> x86_64-pc-windows-msvc.
        // We only build static libraries; avoid CMake try_compile linking an .exe against msvcrtd.lib.
        cfg.arg("-DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY");
        let target_key = format!("CMAKE_TOOLCHAIN_FILE_{}", target.replace('-', "_"));
        let toolchain = env::var(&target_key)
            .or_else(|_| env::var(target_key.to_ascii_uppercase()))
            .or_else(|_| env::var("CMAKE_TOOLCHAIN_FILE"));
        if let Ok(toolchain) = toolchain {
            cfg.arg(format!("-DCMAKE_TOOLCHAIN_FILE={toolchain}"));
            // Allow clang-cl 18 (Ubuntu 24.04) to compile against newer xwin MSVC STL headers.
            cfg.arg("-DCMAKE_CXX_FLAGS=/D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH /DNOMINMAX /D_CRT_SECURE_NO_WARNINGS -Wno-everything");
        } else {
            cfg.arg("-DCMAKE_SYSTEM_NAME=Windows")
                .arg("-DCMAKE_SYSTEM_PROCESSOR=AMD64");
            let cc = env::var("CC_x86_64_pc_windows_msvc")
                .or_else(|_| env::var("CC"))
                .unwrap_or_else(|_| "clang-cl".to_string());
            let cxx = env::var("CXX_x86_64_pc_windows_msvc")
                .or_else(|_| env::var("CXX"))
                .unwrap_or_else(|_| "clang-cl".to_string());
            cfg.arg(format!("-DCMAKE_C_COMPILER={cc}"))
                .arg(format!("-DCMAKE_CXX_COMPILER={cxx}"));
            if let Ok(flags) = env::var("CFLAGS_x86_64_pc_windows_msvc")
                .or_else(|_| env::var("CFLAGS"))
            {
                cfg.arg(format!("-DCMAKE_C_FLAGS={flags}"));
            }
            if let Ok(flags) = env::var("CXXFLAGS_x86_64_pc_windows_msvc")
                .or_else(|_| env::var("CXXFLAGS"))
            {
                cfg.arg(format!("-DCMAKE_CXX_FLAGS={flags}"));
            }
            if has_tool("lld-link") {
                cfg.arg("-DCMAKE_LINKER=lld-link");
            }
            if has_tool("llvm-lib") {
                cfg.arg("-DCMAKE_AR=llvm-lib");
            }
        }
    }

    if is_msvc {
        cfg.arg("-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL");
    }

    run_checked(&mut cfg, &format!("cmake configure for {target}"));

    let jobs = env::var("NUM_JOBS").unwrap_or_else(|_| {
        std::thread::available_parallelism()
            .map(|n| n.get().to_string())
            .unwrap_or_else(|_| "4".to_string())
    });

    let mut build = Command::new(&cmake_bin);
    build
        .arg("--build")
        .arg(build_dir)
        .arg("--config")
        .arg("Release")
        .arg("--target")
        .arg("dxil-spirv-c-static")
        .arg("-j")
        .arg(&jobs);
    run_checked(&mut build, "cmake build dxil-spirv-c-static");

    // Collect all 9 static libraries into a flat directory (handles both single- and multi-config generators).
    let search_subdirs = [
        PathBuf::from("."),
        PathBuf::from("Release"),
        PathBuf::from("bc"),
        PathBuf::from("bc").join("Release"),
        PathBuf::from("third_party"),
        PathBuf::from("third_party").join("Release"),
    ];

    for lib_name in STATIC_LIBS {
        let fname = lib_filename(lib_name, is_msvc);
        let found = search_subdirs
            .iter()
            .map(|sub| build_dir.join(sub).join(&fname))
            .find(|p| p.is_file())
            .unwrap_or_else(|| {
                panic!(
                    "expected static library `{fname}` not found under {}",
                    build_dir.display()
                )
            });
        fs::copy(&found, lib_out_dir.join(&fname)).unwrap_or_else(|e| {
            panic!(
                "failed to copy {} -> {}: {e}",
                found.display(),
                lib_out_dir.join(&fname).display()
            )
        });
    }
}

fn emit_link_directives(lib_dir: &Path, _is_msvc: bool, is_linux: bool, is_macos: bool) {
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    for lib_name in STATIC_LIBS {
        println!("cargo:rustc-link-lib=static={lib_name}");
    }
    if is_linux {
        println!("cargo:rustc-link-lib=dylib=stdc++");
    } else if is_macos {
        println!("cargo:rustc-link-lib=dylib=c++");
    }
}

fn has_tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_checked(cmd: &mut Command, label: &str) {
    let output = cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn `{label}`: {e}"));
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!(
            "`{label}` failed with status {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
            output.status
        );
    }
}
