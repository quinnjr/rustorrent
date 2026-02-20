use std::process::Command;

fn main() {
    // Re-run if any source file, template, or build config changes.
    println!("cargo:rerun-if-changed=assets/src/");
    println!("cargo:rerun-if-changed=assets/index.template.html");
    println!("cargo:rerun-if-changed=assets/build.mjs");
    println!("cargo:rerun-if-changed=assets/package.json");

    // Check if pnpm is available.
    let pnpm = which_pnpm();

    // Ensure node_modules are installed.
    let install_status = Command::new(&pnpm)
        .arg("install")
        .arg("--frozen-lockfile")
        .current_dir("assets")
        .status()
        .expect("failed to run pnpm install — is pnpm installed?");
    if !install_status.success() {
        panic!("pnpm install failed");
    }

    // Build assets (TS → JS → inline into HTML).
    let build_status = Command::new(&pnpm)
        .arg("run")
        .arg("build")
        .current_dir("assets")
        .status()
        .expect("failed to run pnpm build — is node installed?");
    if !build_status.success() {
        panic!("asset build failed");
    }
}

/// Locate `pnpm` on the system PATH.
fn which_pnpm() -> String {
    // Try `pnpm` directly first.
    if Command::new("pnpm")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return "pnpm".to_string();
    }

    // Common fallback paths for pnpm installed via corepack or standalone.
    for path in &[
        "/usr/local/bin/pnpm",
        "/usr/bin/pnpm",
        concat!(env!("HOME"), "/.local/share/pnpm/pnpm"),
    ] {
        if Command::new(path)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return path.to_string();
        }
    }

    panic!(
        "pnpm not found. Install it with: npm install -g pnpm\n\
         Alternatively set PNPM_PATH environment variable."
    );
}
