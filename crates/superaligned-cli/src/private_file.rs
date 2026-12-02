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

pub fn write_private(target: &str, contents: &str) -> std::io::Result<()> {
    let tmp = tmp_name(target);
    let res = (|| {
        let mut f = crate::platform::private_opts()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(contents.as_bytes())?;
        drop(f);
        crate::platform::set_mode(Path::new(&tmp), 0o600)?;
        fs::rename(&tmp, target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}
