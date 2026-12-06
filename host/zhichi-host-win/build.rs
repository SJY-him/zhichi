use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("logo.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if !ico_path.exists() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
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
