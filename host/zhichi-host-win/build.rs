use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    // 1. Compile self-contained NVENC C shim (dynamically loads nvEncodeAPI64.dll at runtime)
    let nvenc_c = manifest_dir.join("src").join("nvenc_shim.c");
    let nvenc_inc = manifest_dir.join("third_party");
    println!("cargo:rerun-if-changed={}", nvenc_c.display());
    println!(
        "cargo:rerun-if-changed={}",
        nvenc_inc.join("nvEncodeAPI.h").display()
    );

    let nvenc_obj = out_dir.join("nvenc_shim.obj");
    let nvenc_lib = out_dir.join("nvenc_shim.lib");

    let cl_status = Command::new("cl.exe")
        .arg("/nologo")
        .arg("/c")
        .arg("/O2")
        .arg("/MD")
        .arg("/W3")
        .arg(format!("/I{}", nvenc_inc.display()))
        .arg(format!("/Fo{}", nvenc_obj.display()))
        .arg(&nvenc_c)
        .status()
        .expect("failed to invoke cl.exe for nvenc_shim.c");
    assert!(cl_status.success(), "cl.exe failed compiling nvenc_shim.c");

    let lib_status = Command::new("lib.exe")
        .arg("/nologo")
        .arg(format!("/OUT:{}", nvenc_lib.display()))
        .arg(&nvenc_obj)
        .status()
        .expect("failed to invoke lib.exe for nvenc_shim.lib");
    assert!(lib_status.success(), "lib.exe failed archiving nvenc_shim.lib");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=nvenc_shim");

    // 2. Embed Windows application icon if present
    let ico_path = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("logo.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if !ico_path.exists() {
        return;
    }

    let rc_file = out_dir.join("zhichi_icon.rc");
    let res_file = out_dir.join("zhichi_icon.res");

    let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");
    let rc_content = format!("1 ICON \"{}\"\n", ico_escaped);
    std::fs::write(&rc_file, rc_content).expect("write zhichi_icon.rc");

    let status = Command::new("rc.exe")
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg={}", res_file.display());
        }
        Ok(s) => {
            println!(
                "cargo:warning=rc.exe exited with status {s}; exe icon not embedded"
            );
        }
        Err(e) => {
            println!(
                "cargo:warning=rc.exe not found ({e}); exe icon not embedded"
            );
        }
    }
}
