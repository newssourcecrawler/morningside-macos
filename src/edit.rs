use crate::{Result, World, authorize, commit_record};
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::Path;

const ACTION: &str = "file.overwrite";
const MAX_EDIT_BYTES: usize = 16 * 1024;

pub(super) fn enact(
    request: &str,
    replacement: &str,
    target: &Path,
    approved: &Path,
    turtle: &Path,
    world: &World,
) -> Result<()> {
    if replacement.len() > MAX_EDIT_BYTES {
        return Err("edit replacement exceeds 16 KiB".into());
    }
    if !authorize(request, target, approved, ACTION)? {
        return Err("COPR refused external edit".into());
    }
    let next_csn = world.next_csn(turtle)?;
    let observed = overwrite_and_observe(target, replacement.as_bytes())?;
    eprintln!(
        "External edit observed: byte-exact file readback ({} bytes)",
        observed.len()
    );
    let mut hex = String::with_capacity(observed.len() * 2);
    for byte in &observed {
        write!(hex, "{byte:02x}")?;
    }
    // COPR has validated the target's ASCII identifier before it enters this record.
    let evidence = format!(
        "{{\"action\":\"{ACTION}\",\"target\":\"{}\",\"external_effect\":\"readback_matched\",\"bytes\":{},\"observed_hex\":\"{hex}\"}}",
        target.display(),
        observed.len()
    );
    let custody = commit_record(turtle, world, &evidence, next_csn)
        .map_err(|error| format!("external edit observed; Turtle custody unresolved: {error}"))?;
    io::stdout().write_all(&custody)?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn overwrite_and_observe(target: &Path, replacement: &[u8]) -> Result<Vec<u8>> {
    use std::fs::{self, OpenOptions};
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    const O_NOFOLLOW: i32 = 0x0100;
    let listed = fs::symlink_metadata(target)?;
    if !listed.is_file() || listed.nlink() != 1 || listed.len() > MAX_EDIT_BYTES as u64 {
        return Err(
            "edit requires a pre-existing regular, single-link file of at most 16 KiB".into(),
        );
    }
    let mut opened = OpenOptions::new()
        .write(true)
        .custom_flags(O_NOFOLLOW)
        .open(target)?;
    let before = opened.metadata()?;
    if !before.is_file()
        || before.nlink() != 1
        || before.len() > MAX_EDIT_BYTES as u64
        || (before.dev(), before.ino()) != (listed.dev(), listed.ino())
    {
        return Err("edit target changed before writing".into());
    }

    let effect = (|| -> Result<Vec<u8>> {
        opened.write_all(replacement)?;
        opened.set_len(replacement.len() as u64)?;
        opened.sync_all()?;

        let read_handle = OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(target)?;
        let after = read_handle.metadata()?;
        if !after.is_file()
            || after.nlink() != 1
            || (after.dev(), after.ino()) != (before.dev(), before.ino())
        {
            return Err("edit target changed before readback".into());
        }
        let mut observed = Vec::new();
        read_handle
            .take(MAX_EDIT_BYTES as u64 + 1)
            .read_to_end(&mut observed)?;
        if observed != replacement {
            return Err("external file readback differs from replacement".into());
        }
        Ok(observed)
    })();
    effect.map_err(|error| {
        format!("external edit outcome unresolved; custody skipped: {error}").into()
    })
}

#[cfg(not(target_os = "macos"))]
fn overwrite_and_observe(_: &Path, _: &[u8]) -> Result<Vec<u8>> {
    Err("external edit requires macOS".into())
}
