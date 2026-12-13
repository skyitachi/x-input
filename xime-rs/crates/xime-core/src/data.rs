//! 静态只读数据加载层：默认外部只读 `mmap`，可选 `--features embed-data` 内嵌。
//!
//! 为什么要从 `include_bytes!` 拆成外部 `mmap`：
//! - 词库、三元语言模型、字形图集与 emoji 合计约 46 MB，全部打进二进制会让单个
//!   可执行文件膨胀到 ~55 MB；改一行 UI 代码也要带着 LTO 重链接整个大文件，
//!   `xime --settings` / `xime --check` 也要映射完整二进制。
//! - 改为外部只读 `mmap`（`PROT_READ | MAP_PRIVATE`）后，零解析、零拷贝语义与
//!   `include_bytes!` 完全一致；`xime`、`xime --dbus`、`xime --settings` 多进程还能
//!   共享同一份内核页缓存，物理内存不翻倍。
//! - 保留 `--features embed-data` 兼容单文件便携构建。
//!
//! 数据目录查找顺序（先找到含 `dict.bin` 的目录即锁定）：
//! 1. `$XIME_DATA_DIR`（显式覆盖，排查/测试优先）
//! 2. `<当前可执行文件所在目录>/../share/xime`（自动适配 `/usr/bin`、`/usr/local/bin`、`~/.local/bin`）
//! 3. `$XDG_DATA_HOME/xime` 或 `$HOME/.local/share/xime`
//! 4. `/usr/share/xime`、`/usr/local/share/xime`
//! 5. 编译期源码目录 `<CARGO_MANIFEST_DIR>/data`（开发期 `cargo test` / `target/release/xime` 零配置直跑）

#[cfg(not(feature = "embed-data"))]
use std::fs::File;
#[cfg(not(feature = "embed-data"))]
use std::os::unix::io::AsRawFd;
#[cfg(not(feature = "embed-data"))]
use std::path::{Path, PathBuf};
#[cfg(not(feature = "embed-data"))]
use std::sync::OnceLock;

#[cfg(feature = "embed-data")]
pub fn data_dir_label() -> String {
    "内置（embed-data）".to_string()
}

#[cfg(not(feature = "embed-data"))]
pub fn data_dir_label() -> String {
    match resolved_dir() {
        Some(p) => p.display().to_string(),
        None => "未找到（检查 XIME_DATA_DIR 或 /usr/share/xime）".to_string(),
    }
}

#[cfg(not(feature = "embed-data"))]
fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(env_dir) = std::env::var("XIME_DATA_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            dirs.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            if let Some(prefix) = bin_dir.parent() {
                dirs.push(prefix.join("share/xime"));
            }
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            dirs.push(PathBuf::from(xdg).join("xime"));
        }
    } else if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            dirs.push(PathBuf::from(home).join(".local/share/xime"));
        }
    }
    dirs.push(PathBuf::from("/usr/share/xime"));
    dirs.push(PathBuf::from("/usr/local/share/xime"));
    // 开发期：crate 位于 xime-rs/crates/xime-core，数据仍在 xime-rs/data。
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data"));
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data"));
    dirs
}

#[cfg(not(feature = "embed-data"))]
fn resolved_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        for d in candidate_dirs() {
            if d.join("dict.bin").is_file() {
                return Some(d);
            }
        }
        None
    })
    .as_deref()
}

/// 将指定文件以只读 `MAP_PRIVATE` 映射进进程地址空间。
/// 映射刻意保持到进程退出（与 `.rodata` 生命周期一致），不暴露 `munmap`。
#[cfg(not(feature = "embed-data"))]
fn mmap_file(path: &Path) -> std::io::Result<&'static [u8]> {
    let file = File::open(path)?;
    let len = file.metadata()?.len() as usize;
    if len == 0 {
        return Ok(&[]);
    }
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error());
    }
    // 内核已持有该文件的映射引用，fd 随 File::drop 关闭是安全的
    let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
    Ok(slice)
}

#[cfg(not(feature = "embed-data"))]
fn load_required(name: &str) -> &'static [u8] {
    if let Some(dir) = resolved_dir() {
        let p = dir.join(name);
        if let Ok(bytes) = mmap_file(&p) {
            return bytes;
        }
    }
    // 兜底：按候选目录逐个查该文件（允许开发/安装目录混放）
    let mut tried = Vec::new();
    for dir in candidate_dirs() {
        let p = dir.join(name);
        if let Ok(bytes) = mmap_file(&p) {
            return bytes;
        }
        tried.push(p.display().to_string());
    }
    panic!(
        "xime: 找不到数据文件 {name}。\n\
         已查找：\n  {}\n\
         请确认已安装数据包（/usr/share/xime）或设置 XIME_DATA_DIR 指向 data/ 目录。",
        tried.join("\n  ")
    );
}

#[cfg(not(feature = "embed-data"))]
fn load_optional(name: &str) -> &'static [u8] {
    if let Some(dir) = resolved_dir() {
        if let Ok(bytes) = mmap_file(&dir.join(name)) {
            return bytes;
        }
    }
    for dir in candidate_dirs() {
        if let Ok(bytes) = mmap_file(&dir.join(name)) {
            return bytes;
        }
    }
    &[]
}

macro_rules! data_blob {
    ($fn_name:ident, $file:literal, required) => {
        pub fn $fn_name() -> &'static [u8] {
            #[cfg(feature = "embed-data")]
            {
                static RAW: &[u8] = include_bytes!(concat!("../../../data/", $file));
                RAW
            }
            #[cfg(not(feature = "embed-data"))]
            {
                static SLOT: OnceLock<&'static [u8]> = OnceLock::new();
                *SLOT.get_or_init(|| load_required($file))
            }
        }
    };
    ($fn_name:ident, $file:literal, optional) => {
        pub fn $fn_name() -> &'static [u8] {
            #[cfg(feature = "embed-data")]
            {
                static RAW: &[u8] = include_bytes!(concat!("../../../data/", $file));
                RAW
            }
            #[cfg(not(feature = "embed-data"))]
            {
                static SLOT: OnceLock<&'static [u8]> = OnceLock::new();
                *SLOT.get_or_init(|| load_optional($file))
            }
        }
    };
}

data_blob!(dict, "dict.bin", required);
data_blob!(val_map, "val_map.bin", optional);
data_blob!(ngram, "ngram.bin", optional);
data_blob!(en, "en.bin", required);
data_blob!(zh, "zh.bin", required);
data_blob!(atlas, "atlas.bin", required);
data_blob!(emoji, "emoji.bin", required);
data_blob!(emoji_keys, "emoji-keys.bin", required);
data_blob!(emoji_vs16, "emoji-vs16.bin", required);
data_blob!(emoji_vec, "emoji-vec.bin", required);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_data_blobs_load_with_expected_magic() {
        assert_eq!(&dict()[..8], b"XIMEIM01");
        assert_eq!(&en()[..8], b"XIMEEN01");
        assert_eq!(&zh()[..8], b"XIMEZH01");
        assert_eq!(&atlas()[..8], b"XIMEAT01");
        assert_eq!(&emoji()[..8], b"XIMEEJ01");
        assert_eq!(&emoji_keys()[..8], b"XIMEEK01");
        assert_eq!(&emoji_vs16()[..8], b"XIMEWV01");
        assert_eq!(&emoji_vec()[..8], b"XIMEEV01");
        if !ngram().is_empty() {
            assert_eq!(&ngram()[..8], b"XIMENG01");
        }
        if !val_map().is_empty() {
            assert_eq!(&val_map()[..8], b"XIMEVM01");
        }
    }
}
