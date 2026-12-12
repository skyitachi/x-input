//! 视图后端契约。
//!
//! # 接缝在哪
//!
//! 视图是**驱动者**，控制器是**被驱动者**：视图跑自己的事件循环，用户每次
//! 操作就调一次 `ctl.apply()`，然后重新 `ctl.model()` 取快照重画。这样做的
//! 好处是后端不需要懂任何业务逻辑——它只知道「有这么一张表单」和「该怎么把
//! 点击翻成一个 Action」。
//!
//! 想换成 GTK4/libadwaita，只需要写一个 `GtkView` 实现 `View`，
//! 把 `FieldValue::Choice` 映射成 `AdwComboRow`、`Table` 映射成列表，
//! 别的（schema、校验、保存、主题令牌）全部复用。
//!
//! 想换成 Qt/Kirigami 或 Web 后端，同理。
//!
//! 刻意不让 `View` 直接持有 `SettingsDoc`：一旦视图能直接改数据，各后端就会
//! 各自实现一套「什么时候校验、什么时候写盘」，最终行为不一致。

use std::path::PathBuf;

use super::form::{Action, FormModel};
use super::theme::Tokens;

/// 控制器。视图通过它读数据、提交操作。
pub trait Controller {
    /// 当前表单快照。视图每次重画前取一次。
    fn model(&self) -> &FormModel;

    /// 本桌面的外观令牌。由控制器统一持有，而不是各后端自己
    /// `Tokens::detect()`：探测要起 `gsettings` 子进程、读一圈配置文件，
    /// 后端自己算就会算两遍，还可能算出不一样的结果。
    fn tokens(&self) -> &Tokens;

    /// 提交一个操作。Err 里的文案是给用户看的，视图负责显示，
    /// 不要自己加工成「操作失败」这种没信息量的话。
    fn apply(&mut self, action: Action) -> Result<(), String>;

    /// 写回配置文件。返回写入路径。
    fn save(&mut self) -> Result<PathBuf, String>;

    /// 丢弃改动。
    fn revert(&mut self);

    /// 关闭前是否需要提示「有未保存的改动」。
    fn is_dirty(&self) -> bool;
}

/// 一个设置界面后端。
pub trait View {
    /// 跑到用户关窗为止。返回 Err 表示这个后端起不来（不是用户取消），
    /// 调用方据此决定要不要退到下一个后端。
    fn run(&mut self, ctl: &mut dyn Controller) -> Result<(), String>;
}
