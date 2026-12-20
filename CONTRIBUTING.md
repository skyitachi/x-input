# 参与贡献

感谢愿意帮 xime 变得更好。这个项目很小，维护者平时也要上班，先读完这几条能省掉来回沟通。

## 报告问题

开 Issue 之前请先：

1. 确认用的是 [最新 Release](https://github.com/skyitachi/xime/releases)；
2. 看一眼 [`docs/xime-app-matrix.md`](docs/xime-app-matrix.md) 与 README 的「卸载与恢复」「能力边界」；
3. 用 Issue 模板填表，**桌面环境（合成器 + 版本）、应用、复现步骤、自检输出**缺一不可。
   自检命令：

   ```sh
   xime --version
   xime-setup --status
   xime-compat status        # 仅使用 xime-both / fcitx5-DBus 前端时需要
   ```

4. 打不出字时，请说明是**所有应用**都不行，还是只有某一个应用；Wayland 原生应用与
   XWayland 应用是两条不同的路径，结论完全不同。

安全或隐私相关问题请不要公开贴日志里的原始按键记录，先脱敏（`~/.local/state/xime/` 下的
`learning.tsv`、`journal.tsv` 会记录输入过的拼音和选词）。

## 开发环境

```sh
# 构建期依赖：稳定版 Rust、python3、pkg-config、libfontconfig1-dev、libfreetype-dev（Debian/Ubuntu 包名）
cd xime-rs
cargo test --workspace --release --locked    # 288 项测试
./build.sh                                   # 生成数据 → 编译 → 测试 → 打包到 dist/
```

- `cargo test` 通过 `.cargo/config.toml` 里的 `XIME_DATA_DIR=data` 固定读取仓库内的
  `data/*.bin`，**不会**受本机已安装的 `/usr/share/xime` 旧数据影响；如需指向别处，覆盖该环境变量即可。
- 重新生成 `data/*.bin`（`sh scripts/gen-data.sh`）需要 `python3-opencc` 与系统 CJK 字体，
  而且很慢；只改代码时不必重跑。
- 候选窗渲染走 Slint 软件渲染；改 UI 前请先看 [`docs/slint-ui.md`](docs/slint-ui.md) 的约束。

## 改词语 / 词库

- 补词只改 [`wayland-ime/tools/extra-words.txt`](wayland-ime/tools/extra-words.txt)（格式：`词<TAB>拼音<TAB>权重`，拼音可省略让脚本自动注音），
  然后 `cd xime-rs && sh scripts/gen-data.sh` 重建。**不要直接改 `data/*.bin`**。
- `extra-words.txt` 只能提频、不能降频；想降低某个词的优先级请改语料或引擎权重，并说明理由。
- 加词前先想一下它会不会改写语料切分（例如加「我们也」会让「我们也会」的二元对消失），
  用 `xime-rs/tools/mkngram --arpa` 核对相关二元条目，见 `xime-rs/README.md` 的「坑三」。
- 改 `dict.bin` 必须同步重建 `ngram.bin` / `val_map.bin` / `zh.bin`（`gen-data.sh` 一条龙），
  只重建其中一个会让上下文消歧静默错位。
- 第三方数据来源与许可见 [`THIRD_PARTY.md`](THIRD_PARTY.md)：**不要提交许可不兼容的语料或词库**
  （例如 msime 词库默认关闭，只有显式 `XIME_USE_MSIME=1` 才会并入）。

## 代码约定

- 函数名、测试函数名一律用英文 `snake_case`；注释、断言消息、字符串字面量用中文没问题。
  需要中文时才用中文注释，解释「为什么」而不是复述代码。
- 提交信息用 Conventional Commits 风格（`fix(...):`、`feat(...):`、`docs:`），中文描述，一行说清改了什么。
- **C 版（`wayland-ime/`）已冻结**：只接受 bug 修复与数据格式对齐，新功能一律写在 `xime-rs/`。
  改 `dict.bin` 布局时要同步重建 `wayland-ime/src/dict_gen.h`。
- 有功能更新时按约定更新版本号（`sh xime-rs/scripts/bump-version.sh --patch|--minor`），并在 `CHANGELOG.md` 补一行。
- 修 bug 请带回归测试；改引擎排序/模糊音/学习行为时，注意现有断言是护栏，改它必须说明为什么。
- 动打包脚本（`xime-rs/packaging/`）时记得安装包内要带 `LICENSE` 与 `THIRD_PARTY.md`。

## 提交 PR

- 从 `master` 开分支，小而专注；一个 PR 只做一件事。
- 本地跑过 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`
  与 `cargo test --workspace --release --locked`；CI 会在 Ubuntu 上跑同一套检查与测试、构建并打 `.deb`。
- 如果改动影响安装、卸载、兼容性或用户可见行为，请同步更新 `README.md` / `README.en.md` 对应段落。
- 新贡献的代码默认按 MIT 许可提交；数据文件请沿用其上游许可并在 `THIRD_PARTY.md` 登记。

## 目前特别欢迎的帮助

- 在 Hyprland / sway / labwc / GNOME 等环境下实测并反馈兼容性矩阵；
- 终端（alacritty / kitty / foot 等）与 XWayland 应用的上屏验证；
- 英文文档校对、常见问题整理；
- 补常用新词（只改 `extra-words.txt`）。
