use std::path::Path;
use std::process::Command;

/// Puts the program `from` at `at`, ready to run. Another process does the
/// copying: a file this one has open for writing is also open in whatever
/// another test starts at that moment, and Linux won't run it until that ends.
pub fn install(from: &Path, at: &Path) {
    let copied = Command::new("cp")
        .arg(from)
        .arg(at)
        .status()
        .expect("cp runs");
    assert!(copied.success());
}
