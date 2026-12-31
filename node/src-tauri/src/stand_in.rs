//! Small programs that stand in for mere.run in tests.

use std::path::Path;
use std::process::Command;

/// Writes a program that can be run at once. Linux refuses to run a file that is
/// still open for writing somewhere, and a program that another test starts at the
/// same moment inherits the files this process has open. So `cp` writes it, and
/// this process never has it open.
pub fn write(path: &Path, script: impl AsRef<[u8]>) {
    use std::os::unix::fs::PermissionsExt;
    let mut draft = path.as_os_str().to_owned();
    draft.push(".draft");
    std::fs::write(&draft, script).expect("a draft of the stand-in");
    let copied = Command::new("cp").arg(&draft).arg(path).status();
    assert!(copied.expect("cp").success(), "the stand-in was not copied");
    std::fs::remove_file(&draft).expect("the draft");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("mode");
}
