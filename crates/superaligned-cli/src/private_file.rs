use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU32 = AtomicU32::new(0);

pub fn tmp_name(target: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "{target}.{}.{:08x}.tmp",
        std::process::id(),
        nanos ^ seq.rotate_left(16)
    )
}

pub fn write_private_bytes(target: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = tmp_name(target);
    let res = (|| {
        let mut f = crate::platform::private_opts()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        drop(f);
        crate::platform::set_mode(Path::new(&tmp), 0o600)?;
        fs::rename(&tmp, target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

pub fn write_private(target: &str, contents: &str) -> std::io::Result<()> {
    write_private_bytes(target, contents.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_private_bytes_writes_raw_bytes_and_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("sa-priv-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let target = dir.join("task.xml");
        let target_str = target.to_string_lossy().into_owned();
        let initial = [0xFFu8, 0xFE, b'<', 0x00, b'T', 0x00, b'>', 0x00];
        write_private_bytes(&target_str, &initial).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fs::read(&target).unwrap_or_default(), initial);

        let updated = [0xFFu8, 0xFE, b'O', 0x00, b'K', 0x00];
        write_private_bytes(&target_str, &updated).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fs::read(&target).unwrap_or_default(), updated);

        write_private(&target_str, "plain").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fs::read_to_string(&target).unwrap_or_default(), "plain");

        let _ = fs::remove_dir_all(&dir);
    }
}
