use std::{
    env,
    error::Error,
    path::{Path, PathBuf},
    process::Command,
};

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(output) = Command::new("where.exe").arg("rc.exe").output()
        && output.status.success()
        && let Ok(text) = String::from_utf8(output.stdout)
        && let Some(first_line) = text.lines().next()
    {
        let path = PathBuf::from(first_line.trim());
        if path.is_file() {
            return Some(path);
        }
    }

    let kits_root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if kits_root.is_dir()
        && let Ok(entries) = std::fs::read_dir(kits_root)
    {
        let mut versions: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        for ver_dir in versions.into_iter().rev() {
            let candidate = ver_dir.join("x64").join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

fn write_version_header(path: &Path) -> Result<(), Box<dyn Error>> {
    let major = env::var("CARGO_PKG_VERSION_MAJOR")?;
    let minor = env::var("CARGO_PKG_VERSION_MINOR")?;
    let patch = env::var("CARGO_PKG_VERSION_PATCH")?;
    let full = env::var("CARGO_PKG_VERSION")?;
    std::fs::write(
        path,
        format!(
            "#define APP_VERSION_NUMBER {major},{minor},{patch},0\n#define APP_VERSION_STRING \"{full}\"\n"
        ),
    )?;
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=assets/app-icon.rc");
    println!("cargo:rerun-if-changed=assets/app-icon.ico");

    if env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return Ok(());
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let rc_file = manifest_dir.join("assets").join("app-icon.rc");
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let res_file = out_dir.join("app-icon.res");
    write_version_header(&out_dir.join("version.h"))?;

    if let Some(rc_exe) = find_rc_exe() {
        let status = Command::new(&rc_exe)
            .arg("/i")
            .arg(&out_dir)
            .arg("/fo")
            .arg(&res_file)
            .arg(&rc_file)
            .current_dir(manifest_dir.join("assets"))
            .status()?;

        if status.success() && res_file.is_file() {
            println!("cargo:rustc-link-arg={}", res_file.display());
            return Ok(());
        }
        return Err(format!("rc.exe failed with exit status {status}").into());
    }

    let precompiled_res = manifest_dir.join("assets").join("app-icon.res");
    if precompiled_res.is_file() {
        println!("cargo:rustc-link-arg={}", precompiled_res.display());
        return Ok(());
    }

    if env::var("PROFILE").as_deref() == Ok("release") {
        return Err("Windows resource compiler rc.exe (and precompiled assets/app-icon.res) not found for release build".into());
    }

    println!(
        "cargo:warning=rc.exe not found; debug binary built without embedded icon/version resource"
    );
    Ok(())
}
