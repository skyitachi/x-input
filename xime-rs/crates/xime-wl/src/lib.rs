//! xime 的公共 Wayland 客户端协议与共享内存封装。
//!
//! 这里只放与输入法业务无关的底层能力：wire 编解码、协议请求构造，以及
//! `wl_shm` 像素内存。上层（`xime` 主包）通过 `xime_wl::*` 使用。

pub mod buffer;
pub mod proto;
pub mod shm;
pub mod wire;

pub use buffer::{ShmBuffer, SHM_FORMAT_ARGB8888};
