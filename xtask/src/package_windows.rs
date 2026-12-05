use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail, ensure};
use kumochi_protocol::constants::{
    BRAIN_EXE, DISPLAY_NAME, GATE_EDITION, ProductIdentity, SHELL_EXE,
};

const TARGET: &str = "x86_64-pc-windows-msvc";
const NSIS_VERSION: &[u8] = b"v3.13";
const PAIR: [&str; 2] = [SHELL_EXE, BRAIN_EXE];
const DOCUMENTS: [&str; 2] = ["LICENSE", "assets/licenses/third-party.txt"];

pub(crate) fn run(mut args: impl Iterator<Item = String>) -> Result<()> {
    let (Some(output), None) = (args.next(), args.next()) else {
        bail!("package-windows takes one new output directory");
    };
    let output = PathBuf::from(output);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("xtask lives inside the workspace")?;
    let version = Command::new("makensis.exe")
        .arg("/VERSION")
        .output()
        .context("put the standalone NSIS 3.13 compiler on PATH")?;
    ensure!(
        version.status.success() && version.stdout == NSIS_VERSION,
        "package-windows requires NSIS 3.13"
    );
    fs::create_dir(&output)
        .with_context(|| format!("creating new directory {}", output.display()))?;
    let size = package(root, &output).with_context(|| {
        format!(
            "{} was left incomplete; use a new output directory to retry",
            output.display()
        )
    })?;
    println!("{}: installer {size} bytes", output.display());
    Ok(())
}

fn package(root: &Path, output: &Path) -> Result<u64> {
    let cache = root.join("target/package-windows-build");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(root)
        .args([
            "build",
            "--locked",
            "--release",
            "--target",
            TARGET,
            "--package",
            "kumochi-shell",
            "--package",
            "kumochi-brain",
            "--bins",
            "--target-dir",
        ])
        .arg(&cache)
        .status()
        .context("running the Windows release build")?;
    ensure!(status.success(), "Windows release build failed: {status}");
    stage(&cache.join(TARGET).join("release"), root, output)?;

    let installer = format!("{DISPLAY_NAME}-Setup.exe");
    let status = Command::new("makensis.exe")
        .current_dir(output)
        .args(["/NOCONFIG", "/NOCD", "/WX", "/V2"])
        .arg(format!("/DPRODUCT_NAME={DISPLAY_NAME}"))
        .arg(format!("/DSETUP_EXE={installer}"))
        .arg(format!("/DSHELL_EXE={SHELL_EXE}"))
        .arg(format!("/DBRAIN_EXE={BRAIN_EXE}"))
        .arg(root.join("xtask/windows/installer.nsi"))
        .status()
        .context("running the NSIS compiler")?;
    ensure!(status.success(), "NSIS compiler failed: {status}");
    Ok(fs::metadata(output.join(installer))?.len())
}

fn stage(images: &Path, root: &Path, output: &Path) -> Result<()> {
    for name in PAIR {
        let bytes = fs::read(images.join(name)).with_context(|| format!("reading {name}"))?;
        ensure!(is_release(&bytes), "{name} is not a release-identity image");
        fs::write(output.join(name), bytes).with_context(|| format!("staging {name}"))?;
    }
    for document in DOCUMENTS.map(Path::new) {
        let name = document
            .file_name()
            .context("a bundled document has a name")?;
        fs::copy(root.join(document), output.join(name))
            .with_context(|| format!("staging {}", document.display()))?;
    }
    Ok(())
}

fn is_release(bytes: &[u8]) -> bool {
    let contains = |needle: &str| {
        bytes
            .windows(needle.len())
            .any(|part| part == needle.as_bytes())
    };
    contains(ProductIdentity::RELEASE.instance_service)
        && !contains(ProductIdentity::DEV.instance_service)
        && !contains(ProductIdentity::GATE.instance_service)
        && !contains(GATE_EDITION)
}

#[cfg(test)]
mod tests {
    use super::is_release;

    #[test]
    fn requires_the_release_identity_without_dev_or_gate_markers() {
        assert!(is_release(b"\0Kumochi instance\0"));
        for refused in [
            b"".as_slice(),
            b"Kumochi instanc",
            b"Kumochi Dev instance",
            b"Kumochi Gate instance",
            b"Kumochi instance\0Kumochi Dev instance",
            b"Kumochi instance\0Kumochi Gate instance",
            b"Kumochi instance\0kumochi-edition-gate",
        ] {
            assert!(!is_release(refused), "accepted {refused:?}");
        }
    }
}
