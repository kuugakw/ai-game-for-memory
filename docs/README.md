# 文档索引

> [返回项目主页](../README.md)

主页只做概览；按你要解决的问题往下看。

## 上手与使用

| 文档 | 适合什么情况 |
|---|---|
| [使用指南](USAGE.md) | 第一次接入；完整 Rust 示例、常用 API、`agfm` 命令行与示例运行方式 |
| [游戏接入层 GameMemory](GAME_MEMORY.md) | 做单机游戏 / 游戏服务器：观察认知、触发召回与使用强度、章节 / 任务摘要、关系史、承诺计划与提醒、幂等事件、显式回合、游戏存档 |
| [功能详解](FEATURES.md) | 想了解各记忆层到底做什么、如何写入 / 检索 / 恢复、行为与边界 |
| [配置与数据布局](CONFIGURATION.md) | `Config` 字段、默认值、数据目录、写入与恢复边界 |
| [参数默认值对照](PARAMETERS.md) | 为什么是这些数值；与同作者 `dsh-ai-for-memory` 实战默认的对照，以及未照搬项 |

## 维护与边界

| 文档 | 适合什么情况 |
|---|---|
| [设计说明](DESIGN.md) | 维护者向：设计取舍、数据格式、不变量、失败与恢复细节 |
| [已知限制与后续方向](LIMITATIONS.md) | 使用前确认边界：哪些不是目标、哪些还没有、哪些留给宿主 |
| [测试与质量门禁](TESTING.md) | 本地复现 CI、测试范围、平台与发布检查 |
| [来源、原型与 DSH 插件的关系](ORIGIN.md) | 想了解项目从哪来、与作者其它项目的关系、数据兼容与致谢 |

## 版本

- [更新记录](../CHANGELOG.md)
- [v0.4.1 发布说明](release-notes-v0.4.1.md)：游戏认知层语义审计修复（幂等元数据、pending 有效时间 / 校验、观察唯一性）
- [v0.4.0 发布说明](release-notes-v0.4.0.md)：角色观察 / 触发召回 / 叙事摘要 / 关系史与承诺计划 / 幂等事件
- [v0.3.2 发布说明](release-notes-v0.3.2.md)：快照 / Episode 时间排序、长文件名与刷盘错误传播修复
- [v0.3.1 发布说明](release-notes-v0.3.1.md)：按 `dsh-ai-for-memory` 实战默认校准检索 / 上下文参数
- [v0.3.0 发布说明](release-notes-v0.3.0.md)：`GameMemory` 游戏接入层
- 历史版本：[v0.2.1](release-notes-v0.2.1.md) · [v0.2.0](release-notes-v0.2.0.md) · [v0.1.2](release-notes-v0.1.2.md) · [v0.1.1](release-notes-v0.1.1.md) · [v0.1.0](release-notes-v0.1.0.md)
