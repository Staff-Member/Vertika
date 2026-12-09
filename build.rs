//! Windows builds get the app icon and version details in the exe; every
//! build records the git commit.

fn main() {
    println!("cargo:rerun-if-changed=assets/vertika.ico");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/logs/HEAD");
    // The commit, for source-breakage reports.
    if let Ok(out) = std::process::Command::new("git").args(["rev-parse", "--short", "HEAD"]).output()
        && out.status.success()
    {
        println!("cargo:rustc-env=VERTIKA_COMMIT={}", String::from_utf8_lossy(&out.stdout).trim());
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/vertika.ico");
        res.set("ProductName", "Vertika");
        res.set("FileDescription", "Vertika");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed the icon: {e}");
        }
    }
}
