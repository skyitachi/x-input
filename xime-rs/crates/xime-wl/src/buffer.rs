//! `wl_shm_pool` + `wl_buffer` 的生命周期封装。
//!
//! 主包里 Wayland 候选窗、layer-shell 候选窗、设置页窗口原本各写了一套
//! 「尺寸不变就复用、变了就销毁重建」的逻辑，opcode 顺序与错误处理略有出入。
//! 这里收口成一份实现，避免三处漂移。

use std::io;

use crate::proto;
use crate::shm::Shm;
use crate::wire::Conn;

/// wl_shm 的 `argb8888` 格式枚举值。
pub const SHM_FORMAT_ARGB8888: u32 = 0;

/// 一块绑定到 `wl_buffer` 的共享内存。
pub struct ShmBuffer {
    pub shm: Shm,
    pub pool: u32,
    pub buffer: u32,
    pub w: i32,
    pub h: i32,
}

impl ShmBuffer {
    /// 确保 `slot` 里有一块 `w × h` 的缓冲。
    ///
    /// 尺寸一致时原地复用，不向合成器发任何请求；尺寸变化时先销毁旧
    /// `wl_buffer` 与 `wl_shm_pool`，再按 `create_pool` → `pool_create_buffer`
    /// 的顺序重建。返回的引用可直接用于 `upload` 后取 `buffer` 号。
    pub fn ensure<'a>(
        slot: &'a mut Option<ShmBuffer>,
        conn: &mut Conn,
        shm_global: u32,
        name: &str,
        w: i32,
        h: i32,
    ) -> io::Result<&'a mut ShmBuffer> {
        let unchanged = matches!(slot.as_ref(), Some(b) if b.w == w && b.h == h);
        if unchanged {
            return Ok(slot.as_mut().expect("unchanged 时槽里必有缓冲"));
        }

        if w <= 0 || h <= 0 {
            return Err(invalid(format!("wl_shm 尺寸非法：{w}x{h}")));
        }
        let size = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| invalid(format!("wl_shm 尺寸溢出：{w}x{h}")))?;
        if size > i32::MAX as usize {
            return Err(invalid(format!("wl_shm 尺寸超出协议范围：{w}x{h}")));
        }
        let stride = w
            .checked_mul(4)
            .ok_or_else(|| invalid(format!("wl_shm stride 溢出：{w}x{h}")))?;

        Self::destroy(slot, conn)?;

        let shm = Shm::new(name, size)?;
        let fd = shm.fd;
        let pool = conn.alloc_id();
        proto::create_pool(conn, shm_global, pool, fd, size as i32)?;
        let buffer = conn.alloc_id();
        proto::pool_create_buffer(conn, pool, buffer, 0, w, h, stride, SHM_FORMAT_ARGB8888)?;
        *slot = Some(ShmBuffer {
            shm,
            pool,
            buffer,
            w,
            h,
        });
        Ok(slot.as_mut().expect("刚写入缓冲"))
    }

    /// 销毁槽里的缓冲（若有）。顺序必须是先 `wl_buffer` 后 `wl_shm_pool`。
    pub fn destroy(slot: &mut Option<ShmBuffer>, conn: &mut Conn) -> io::Result<()> {
        if let Some(b) = slot.take() {
            proto::buffer_destroy(conn, b.buffer)?;
            proto::pool_destroy(conn, b.pool)?;
        }
        Ok(())
    }
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Incoming;
    use std::os::unix::io::RawFd;

    const SHM_GLOBAL: u32 = 7;

    fn socketpair() -> (RawFd, RawFd) {
        let mut fds = [0 as RawFd; 2];
        let r = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
        assert_eq!(r, 0, "socketpair 失败");
        (fds[0], fds[1])
    }

    /// 收下当前所有消息。
    ///
    /// 带 SCM_RIGHTS 的 `sendmsg` 会让内核在 fd 边界处提前返回一次 recvmsg，
    /// 因此不能只调一次 `fill`；循环到确实没有可读数据为止。
    fn collect(peer: &mut Conn) -> Vec<Incoming> {
        let mut out = Vec::new();
        let mut first = true;
        loop {
            let timeout = if first { 1000 } else { 100 };
            if !peer.wait(timeout).unwrap() {
                break;
            }
            first = false;
            peer.fill().unwrap();
            while let Some(m) = peer.next_msg() {
                out.push(m);
            }
        }
        out
    }

    fn assert_no_message(peer: &mut Conn) {
        assert!(!peer.wait(10).unwrap(), "不应再有 Wayland 请求");
    }

    #[test]
    fn ensure_reuses_buffer_when_size_unchanged() {
        let (a, b) = socketpair();
        let mut conn = Conn::from_fd(a);
        let mut peer = Conn::from_fd(b);
        let mut slot = None;

        let first = {
            let buf = ShmBuffer::ensure(&mut slot, &mut conn, SHM_GLOBAL, "test", 16, 16).unwrap();
            (buf.pool, buf.buffer)
        };
        let msgs = collect(&mut peer);
        assert_eq!(
            msgs.len(),
            2,
            "首次创建应只发 create_pool + pool_create_buffer"
        );
        assert_eq!(
            (msgs[0].obj, msgs[0].opcode),
            (SHM_GLOBAL, 0),
            "wl_shm.create_pool"
        );
        assert_eq!(
            (msgs[1].obj, msgs[1].opcode),
            (first.0, 0),
            "wl_shm_pool.create_buffer"
        );
        assert!(peer.take_fd() >= 0, "create_pool 应随消息带一个 fd");

        let second = {
            let buf = ShmBuffer::ensure(&mut slot, &mut conn, SHM_GLOBAL, "test", 16, 16).unwrap();
            (buf.pool, buf.buffer)
        };
        assert_eq!(first, second, "尺寸不变应复用同一对 pool/buffer");
        assert_no_message(&mut peer);
    }

    #[test]
    fn ensure_destroys_old_and_creates_new_on_resize() {
        let (a, b) = socketpair();
        let mut conn = Conn::from_fd(a);
        let mut peer = Conn::from_fd(b);
        let mut slot = None;

        let first = {
            let buf = ShmBuffer::ensure(&mut slot, &mut conn, SHM_GLOBAL, "test", 16, 16).unwrap();
            (buf.pool, buf.buffer)
        };
        collect(&mut peer);
        let _ = peer.take_fd();

        let second = {
            let buf = ShmBuffer::ensure(&mut slot, &mut conn, SHM_GLOBAL, "test", 32, 24).unwrap();
            (buf.pool, buf.buffer)
        };
        let msgs = collect(&mut peer);
        assert_eq!(msgs.len(), 4, "换尺寸应发 4 条请求");
        assert_eq!(
            (msgs[0].obj, msgs[0].opcode),
            (first.1, 0),
            "先 wl_buffer.destroy"
        );
        assert_eq!(
            (msgs[1].obj, msgs[1].opcode),
            (first.0, 1),
            "再 wl_shm_pool.destroy"
        );
        assert_eq!(
            (msgs[2].obj, msgs[2].opcode),
            (SHM_GLOBAL, 0),
            "重新 create_pool"
        );
        assert_eq!(
            (msgs[3].obj, msgs[3].opcode),
            (second.0, 0),
            "重新 create_buffer"
        );
        assert_ne!(first, second, "换尺寸后应使用新的 pool/buffer");
        assert!(peer.take_fd() >= 0, "重建的 create_pool 应带 fd");
    }

    #[test]
    fn destroy_clears_slot_and_sends_requests() {
        let (a, b) = socketpair();
        let mut conn = Conn::from_fd(a);
        let mut peer = Conn::from_fd(b);
        let mut slot = None;

        let ids = {
            let buf = ShmBuffer::ensure(&mut slot, &mut conn, SHM_GLOBAL, "test", 8, 8).unwrap();
            (buf.pool, buf.buffer)
        };
        collect(&mut peer);
        let _ = peer.take_fd();

        ShmBuffer::destroy(&mut slot, &mut conn).unwrap();
        assert!(slot.is_none(), "destroy 后槽应清空");

        let msgs = collect(&mut peer);
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            (msgs[0].obj, msgs[0].opcode),
            (ids.1, 0),
            "wl_buffer.destroy"
        );
        assert_eq!(
            (msgs[1].obj, msgs[1].opcode),
            (ids.0, 1),
            "wl_shm_pool.destroy"
        );
    }

    #[test]
    fn ensure_rejects_invalid_size_without_sending() {
        let (a, b) = socketpair();
        let mut conn = Conn::from_fd(a);
        let mut peer = Conn::from_fd(b);
        let mut slot = None;

        assert!(ShmBuffer::ensure(&mut slot, &mut conn, SHM_GLOBAL, "test", 0, 8).is_err());
        assert!(ShmBuffer::ensure(&mut slot, &mut conn, SHM_GLOBAL, "test", 8, -1).is_err());
        assert!(slot.is_none());
        assert_no_message(&mut peer);
    }
}
