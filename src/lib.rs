//! 面向 MC 枪战服务器的 Phanerite Core 专用启动器。
//!
//! 设计前提：枪战服务器要求所有玩家**进服前**持有完全一致的整合包内容，
//! 因此本启动器把「对齐」放在 `launch()` 之前当作硬前置条件，不存在
//! 「先进入游戏、再后台更新」的路径。
//!
//! # 流水线
//!
//! ```text
//! 阶段一  remote    从编译期固定的 URI 取 mrpack，条件请求 + 哈希比对定版本
//! 阶段二  mrpack    ZIP 解析、files[] 转 Core 任务、overrides 落盘
//! 阶段三  install   同一个 Downloader 执行全部任务，逐个文件 SHA1/SHA512 校验
//! 阶段四  launch    JavaManager 备 Java、构造账号、launch 并等待退出
//! 阶段五  state     校验通过后原子切换生效指针，再清理旧实例
//! ```
//!
//! 任何阶段失败都返回带 [`Stage`](error::Stage) 的
//! [`StageError`](error::StageError)，**没有**回退到旧版本启动的分支。
//!
//! # 模块
//!
//! - [`config`]：编译期常量（远端 URI、并发度等）
//! - [`error`]：阶段化错误
//! - [`mrpack`]：mrpack 解析，含路径穿越防护
//! - [`mirror`]：BMCLAPI + Modrinth 代理的组合镜像
//! - [`remote`]：阶段一的拉取
//! - [`state`]：本地状态与更新判定
//! - [`install`]：阶段二/三/五的安装编排
//! - [`launch`]：阶段四
//! - [`hash`]：SHA1/SHA512 落盘校验

pub mod config;
pub mod error;
pub mod gui;
pub mod hash;
pub mod install;
pub mod progress;
pub mod launch;
pub mod mirror;
pub mod mrpack;
pub mod remote;
pub mod state;
