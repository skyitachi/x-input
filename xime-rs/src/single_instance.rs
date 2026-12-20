//! 单实例锁。
//!
//! xime 可能同时被多个入口拉起：systemd 用户单元、KWin（kwinrc InputMethod）、
//! XDG autostart、用户手工执行。输入法席位本身要求独占，但不是所有合成器都会
//! 在第二个绑定者出现时明确拒绝——Hyprland 就只是静默换人，表现为「候选窗
//! 时有时无」。一把会话级 flock 把这一整类问题挡掉：先到先得，后来者立即退出。
//!
//! 锁文件放在 XDG_RUNTIME_DIR（tmpfs，登录会话级，重启即清）。

use std::os::unix::io::RawFd;

pub enum Lock {
    /// 本进程持有锁，fd 刻意不关闭——锁要活到进程结束（关闭即释放）
    #[allow(dead_code)]
    Acquired(RawFd),
    /// 已有实例在跑
    Busy,
    /// 锁文件建不出来（XDG_RUNTIME_DIR 不可写之类）：不能因为锁失败就不当输入法
    Unavailable,
}

/// true = 本进程可以继续当输入法；false = 已有实例，该退出。
///
/// 保留给只关心布尔的旧调用方；需要显式释放时用 [`try_lock_guard`]。
#[allow(dead_code)]
pub fn try_lock() -> bool {
    !matches!(acquire(), Lock::Busy)
}

/// 可显式释放的单实例锁。
///
/// `--both` 在 Wayland 前端退出、退化为纯 DBus 守护时必须主动放锁，否则随后由
/// KWin 拉起的 Wayland 实例会被这把锁挡在门外。注意不要给 `enum Lock` 加
/// `Drop`：`try_lock()` 正是靠「拿到 fd 后故意不关」把锁留到进程结束。
pub struct LockGuard(Option<RawFd>);

impl Drop for LockGuard {
    fn drop(&mut self) {
        if let Some(fd) = self.0.take() {
            unsafe { libc::close(fd) };
        }
    }
}

/// 拿锁并返回可 drop 的守卫。
///
/// - `None`：已有实例（Busy），调用方应退出；
/// - `Some(guard)`：拿到锁，或锁文件不可用（Unavailable，退化为不加锁）。
pub fn try_lock_guard() -> Option<LockGuard> {
    match acquire() {
        Lock::Acquired(fd) => Some(LockGuard(Some(fd))),
        Lock::Unavailable => Some(LockGuard(None)),
        Lock::Busy => None,
    }
}

#[cfg(test)]
fn guard_at(path: &str) -> Option<LockGuard> {
    match acquire_at(path) {
        Lock::Acquired(fd) => Some(LockGuard(Some(fd))),
        Lock::Unavailable => Some(LockGuard(None)),
        Lock::Busy => None,
    }
}

fn lock_path() -> Option<String> {
    let dir = std::env::var("XDG_RUNTIME_DIR").ok()?;
    if dir.is_empty() {
        return None;
    }
    Some(format!("{dir}/xime.lock"))
}

pub fn acquire() -> Lock {
    match lock_path() {
        Some(p) => acquire_at(&p),
        None => Lock::Unavailable,
    }
}

fn acquire_at(path: &str) -> Lock {
    let cpath = match std::ffi::CString::new(path) {
        Ok(c) => c,
        Err(_) => return Lock::Unavailable,
    };
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Lock::Unavailable;
    }
    if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        unsafe { libc::close(fd) };
        return Lock::Busy;
    }
    Lock::Acquired(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(tag: &str) -> String {
        let d = std::env::temp_dir().join(format!("xime-lock-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("xime.lock").to_str().unwrap().to_string()
    }

    #[test]
    fn second_lock_rejected() {
        let p = tmp_path("busy");
        match acquire_at(&p) {
            Lock::Acquired(fd) => {
                assert!(matches!(acquire_at(&p), Lock::Busy), "第二个进程应拿不到锁");
                unsafe { libc::close(fd) };
            }
            _ => panic!("空目录下首次加锁应成功"),
        }
        let _ = std::fs::remove_dir_all(std::path::Path::new(&p).parent().unwrap());
    }

    #[test]
    fn lock_released_on_process_exit() {
        let p = tmp_path("release");
        match acquire_at(&p) {
            Lock::Acquired(fd) => {
                unsafe { libc::close(fd) };
                match acquire_at(&p) {
                    Lock::Acquired(fd2) => unsafe {
                        libc::close(fd2);
                    },
                    _ => panic!("释放后应能重新拿锁"),
                }
            }
            _ => panic!("首次加锁应成功"),
        }
        let _ = std::fs::remove_dir_all(std::path::Path::new(&p).parent().unwrap());
    }

    #[test]
    fn unwritable_dir_degrades_to_available() {
        assert!(matches!(
            acquire_at("/nonexistent-dir-xyz/xime.lock"),
            Lock::Unavailable
        ));
    }

    #[test]
    fn lock_guard_releases_on_drop() {
        let p = tmp_path("guard");
        let guard = guard_at(&p).expect("空目录下首次加锁应成功");
        assert!(guard_at(&p).is_none(), "守卫存活期间第二个加锁应失败");
        drop(guard);
        let again = guard_at(&p).expect("drop 守卫后应能立刻重新加锁");
        drop(again);
        let _ = std::fs::remove_dir_all(std::path::Path::new(&p).parent().unwrap());
    }
}
