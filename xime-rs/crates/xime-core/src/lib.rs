//! xime 的核心引擎：词库、语言模型、解码、会话状态机、配置与渲染原语。
//!
//! 这个 crate 刻意不依赖 Wayland / D-Bus / X11 / Slint：`cargo test -p xime-core`
//! 不会触发 Slint 的 `build.rs`，可以在秒级完成；核心逻辑也可以脱离桌面环境单测。

pub mod app_mode;
pub mod config;
pub mod data;
pub mod dict;
pub mod emoji;
pub mod emoji_vec;
pub mod en;
pub mod engine;
pub mod font;
pub mod fuzzy;
pub mod im_state;
pub mod keymap;
pub mod learning;
pub mod ngram;
pub mod popup;
pub mod render;
pub mod session;
pub mod skin;
pub mod zh;
