//! 界面预览：用伪造的进度快照渲染窗口，便于在无显示环境下截图核对。
//!
//! ```bash
//! # 需要 gui-screenshot（eframe 的 __screenshot）来在第 2 帧后出图
//! EFRAME_SCREENSHOT_TO=/tmp/err.png DISPLAY=:99 \
//!   cargo run --example gui_preview --features gui-screenshot -- error
//! ```
use dusk_launcher::error::{Stage, StageError};
use dusk_launcher::progress::Progress;

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "progress".to_string());
    let progress = Progress::new(false);

    match mode.as_str() {
        "error" => {
            progress.section(
                Stage::RemoteFetch,
                "[1/4] 检查远端整合包：https://example.invalid/dusk/gunpack.mrpack",
            );
            progress.fail(&StageError::new(
                Stage::RemoteFetch,
                "下载 https://example.invalid/dusk/gunpack.mrpack：HTTP error: \
                 failed to lookup address information: Name or service not known",
            ));
        }
        "verify-fail" => {
            progress.section(Stage::Verification, "[2/4] 安装并校验整合包（需要更新 → 1.0.1）");
            progress.fail(&StageError::new(
                Stage::Verification,
                "以下文件在重试 2 次后仍未通过哈希校验，已中止启动：mods/tacz-1.0.3.jar（SHA512 不匹配）",
            ));
        }
        "done" => {
            progress.section(Stage::Launch, "[4/4] 启动游戏");
            progress.note("账号：离线账号 Player");
            progress.finish(Some(0));
        }
        _ => {
            progress.section(
                Stage::FileDownload,
                "[2/4] 安装并校验整合包（需要更新 → 1.0.1-e2e）",
            );
            progress.note("共 4007 个下载任务，并发 8");
            progress.download(
                312 * 1024 * 1024,
                640 * 1024 * 1024,
                1832,
                8,
                4007,
            );
        }
    }

    if let Err(error) = dusk_launcher::gui::run(progress, || 0) {
        eprintln!("无法创建窗口：{error}");
    }
}
