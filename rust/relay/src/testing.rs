use std::{path::PathBuf, sync::LazyLock};

static FOLDER: LazyLock<PathBuf> = LazyLock::new(|| {
    extern "C" fn remove() {
        let _ = std::fs::remove_dir_all(&*FOLDER);
    }
    let name = format!("r-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let folder = std::env::temp_dir().canonicalize().unwrap().join(name);
    std::fs::create_dir(&folder).unwrap();
    unsafe { libc::atexit(remove) };
    folder
});

pub(crate) fn temp_dir() -> PathBuf {
    FOLDER.clone()
}
