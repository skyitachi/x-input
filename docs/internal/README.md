# 内部文档归档

这里放的是项目开发过程中的**施工计划与内部设计稿**（多数由 AI 辅助产出，用于当时那一轮重构或功能落地），
归档备查，**不是面向用户的文档**。对外文档请看仓库根 [`README.md`](../../README.md) 与 [`docs/`](../)。

文档中的部分绝对路径、工具名、版本号已按当时环境写成或做过脱敏，可能与当前代码不一致；
要了解现在的实现，以源码与根 README 为准。

| 文档 | 内容 |
|---|---|
| [`p1-architecture-plan.md`](p1-architecture-plan.md) | P1 架构重构：Cargo Workspace 拆分（`xime-wl` / `xime-core`）、共享 Slint 渲染线程、`xime --both` 单进程多前端 |
| [`p1-execution-plan.md`](p1-execution-plan.md) | P1 可执行任务拆分、验收命令与提交/回滚点 |
| [`p2-architecture-plan.md`](p2-architecture-plan.md) | P2 架构与执行计划（配置共享、热重载、Focus 等） |
| [`msime-comparison.md`](msime-comparison.md) | msime 词库 / 语言模型 / 学习系统调研对比 |
| [`msime-ui-plan.md`](msime-ui-plan.md) | MSIME 风格候选窗复刻方案 |
| [`typo-learning-plan.md`](typo-learning-plan.md) | 错拼学习（Typo Learning）设计方案 |
| [`learning-ranking-plan.md`](learning-ranking-plan.md) | 选词学习提频与用户词优先级修复计划 |
| [`settings-app-picker-plan.md`](settings-app-picker-plan.md) | 设置页程序选择器计划 |
