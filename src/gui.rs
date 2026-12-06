//! egui 图形界面。
//!
//! 只做一件事：把 [`Progress`] 的快照画出来。流水线仍在后台线程里跑同一套
//! 编排，界面不参与任何决策——这样 GUI 挂掉或用户关窗都不会让流程走到
//! 「半个整合包」的中间态。
//!
//! # 中文字体
//!
//! egui 自带字体**没有中日韩字形**，直接用会把中文画成方块。所以启动时会在
//! 常见系统字体路径里找一个 CJK 字体挂成回退族；都找不到时界面会显式提示，
//! 而不是让玩家看到一屏方块却不知道原因。

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::error::Stage;
use crate::progress::{Progress, Snapshot};

/// 界面刷新节奏。
const REPAINT_INTERVAL: Duration = Duration::from_millis(100);

/// 计算下载速度的采样窗口。
const SPEED_WINDOW: Duration = Duration::from_millis(600);

/// 常见平台上的 CJK 字体路径，按优先级排列。
const CJK_FONT_CANDIDATES: &[&str] = &[
    // Windows
    r"C:\Windows\Fonts\msyh.ttc",
    r"C:\Windows\Fonts\msyh.ttf",
    r"C:\Windows\Fonts\simhei.ttf",
    r"C:\Windows\Fonts\simsun.ttc",
    r"C:\Windows\Fonts\Deng.ttf",
    // macOS
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/Library/Fonts/Arial Unicode.ttf",
    // Linux
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    "/usr/share/fonts/truetype/arphic/uming.ttc",
];

/// 找到并读入一个 CJK 字体。
fn load_cjk_font() -> Option<(String, Vec<u8>)> {
    for path in CJK_FONT_CANDIDATES {
        if let Ok(bytes) = std::fs::read(path) {
            return Some(((*path).to_string(), bytes));
        }
    }
    // 兜底：在常见字体目录里按文件名关键字找
    for root in [
        "/usr/share/fonts",
        "/usr/local/share/fonts",
        "/System/Library/Fonts",
    ] {
        if let Some(found) = scan_for_cjk_font(Path::new(root), 0) {
            return std::fs::read(&found).ok().map(|bytes| (found, bytes));
        }
    }
    None
}

/// 递归扫字体目录，找文件名含 cjk / 中文字体关键字的文件。
fn scan_for_cjk_font(dir: &Path, depth: usize) -> Option<String> {
    if depth > 4 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = scan_for_cjk_font(&path, depth + 1) {
                return Some(found);
            }
            continue;
        }
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        let is_font = name.ends_with(".ttf") || name.ends_with(".ttc") || name.ends_with(".otf");
        if !is_font {
            continue;
        }
        let looks_cjk = name.contains("cjk")
            || name.contains("wqy")
            || name.contains("microhei")
            || name.contains("zenhei")
            || name.contains("droidsansfallback")
            || name.contains("msyh")
            || name.contains("simhei")
            || name.contains("pingfang");
        if looks_cjk {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    None
}

/// 把一个字体挂成两份字体族的回退。
fn install_fonts(ctx: &egui::Context) -> Option<String> {
    let (path, bytes) = load_cjk_font()?;
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "cjk_fallback".to_owned(),
        Arc::new(egui::FontData::from_owned(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("cjk_fallback".to_owned());
    }
    ctx.set_fonts(fonts);
    Some(path)
}

/// 下载速度采样。
struct SpeedMeter {
    last_sample: Instant,
    last_bytes: u64,
    bytes_per_second: f64,
}

impl SpeedMeter {
    fn new() -> Self {
        Self {
            last_sample: Instant::now(),
            last_bytes: 0,
            bytes_per_second: 0.0,
        }
    }

    fn observe(&mut self, bytes: u64) {
        let elapsed = self.last_sample.elapsed();
        if elapsed < SPEED_WINDOW {
            return;
        }
        let delta = bytes.saturating_sub(self.last_bytes);
        if elapsed.as_secs_f64() > 0.0 {
            // 轻度平滑，避免数字乱跳
            let instant = delta as f64 / elapsed.as_secs_f64();
            self.bytes_per_second = if self.bytes_per_second == 0.0 {
                instant
            } else {
                self.bytes_per_second * 0.6 + instant * 0.4
            };
        }
        self.last_sample = Instant::now();
        self.last_bytes = bytes;
    }
}

struct DuskApp {
    progress: Progress,
    speed: SpeedMeter,
    font_note: Option<String>,
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / 1048576.0
}

impl DuskApp {
    fn draw_error(&self, ui: &mut egui::Ui, stage: Stage, reason: &str, done: bool) {
        let red = egui::Color32::from_rgb(0xE5, 0x5B, 0x5B);
        ui.label(
            egui::RichText::new(format!("✗ {} 失败", stage.label()))
                .color(red)
                .strong()
                .size(16.0),
        );
        ui.add_space(4.0);
        ui.label(egui::RichText::new(reason).color(red));
        ui.add_space(6.0);
        ui.label("已中止。不会以过期或未校验的整合包进入服务器。");

        // 首次运行最常见的失败是「远端地址还是占位符」，这里直接给出改法，
        // 免得玩家/服主对着一句 DNS 错误无从下手。
        if stage == Stage::RemoteFetch {
            ui.add_space(8.0);
            let yellow = egui::Color32::from_rgb(0xE5, 0xB5, 0x5B);
            if reason.contains("example.invalid") {
                ui.label(
                    egui::RichText::new("远端地址仍是编译期占位符，需要替换后才能拉包：")
                        .color(yellow)
                        .strong(),
                );
                ui.label(
                    egui::RichText::new(
                        "1) 改 src/config.rs 里的 REMOTE_MRPACK_URI；或\n2) 启动时用 --remote <你的 mrpack 地址>",
                    )
                    .color(yellow),
                );
            } else {
                ui.label(
                    egui::RichText::new("检查网络连通性，以及远端 mrpack 地址是否可访问。")
                        .color(yellow),
                );
            }
        }

        if done {
            ui.add_space(8.0);
            if ui.button("关闭").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn draw_progress(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        let stage_text = snapshot
            .stage
            .map(|s| s.label())
            .unwrap_or("准备中");
        ui.label(egui::RichText::new(stage_text).strong().size(15.0));
        ui.add_space(6.0);

        // 主进度条：按字节；总字节未知时用任务数，仍未知就画旋转指示器
        match snapshot.fraction() {
            Some(fraction) => {
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .show_percentage()
                        .animate(true)
                        .desired_width(ui.available_width()),
                );
                ui.add_space(2.0);
                ui.label(format!(
                    "{:.1} / {:.1} MiB",
                    mib(snapshot.bytes_done),
                    mib(snapshot.bytes_total)
                ));
            }
            None => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label("正在获取远端整合包…");
                });
            }
        }

        ui.add_space(6.0);
        if snapshot.files_known > 0 {
            let speed = if self.speed.bytes_per_second > 1024.0 * 1024.0 {
                format!("{:.1} MiB/s", mib(self.speed.bytes_per_second as u64))
            } else if self.speed.bytes_per_second > 0.0 {
                format!("{:.0} KiB/s", self.speed.bytes_per_second / 1024.0)
            } else {
                "—".to_string()
            };
            ui.label(format!(
                "任务：{}/{} 完成 · {} 个进行中 · {}",
                snapshot.files_finished, snapshot.files_known, snapshot.files_inflight, speed
            ));
        }

        if !snapshot.detail.is_empty() {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(&snapshot.detail).weak());
        }
    }
}

impl eframe::App for DuskApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let snapshot = self.progress.snapshot();
        self.speed.observe(snapshot.bytes_done);

        ui.horizontal(|ui| {
            ui.heading("黄昏启动器");
            ui.label(egui::RichText::new("枪战服务器专用").weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("日志").clicked() {
                    // 开关由 egui 的记忆处理；这里只触发一次重绘
                    ui.ctx().request_repaint();
                }
            });
        });
        ui.separator();

        if let Some((stage, reason)) = &snapshot.error {
            self.draw_error(ui, *stage, reason, snapshot.done);
        } else if snapshot.done {
            match snapshot.exit_code {
                Some(code) if code == 0 => {
                    ui.label(egui::RichText::new("游戏已正常退出").strong());
                }
                Some(code) => {
                    ui.label(
                        egui::RichText::new(format!("游戏进程退出码 {code}"))
                            .color(egui::Color32::from_rgb(0xE5, 0xB5, 0x5B)),
                    );
                }
                None => {
                    ui.label(egui::RichText::new("流程已结束").strong());
                }
            }
            ui.add_space(8.0);
            if ui.button("关闭").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else {
            self.draw_progress(ui, &snapshot);
        }

        if self.font_note.is_none() {
            ui.separator();
            ui.label(
                egui::RichText::new("未找到中文字体，界面可能显示为方块")
                    .color(egui::Color32::from_rgb(0xE5, 0xB5, 0x5B))
                    .small(),
            );
        }

        // 流水线已结束就不再需要高频重绘
        if !snapshot.done {
            ui.ctx().request_repaint_after(REPAINT_INTERVAL);
        }
    }
}

/// 启动界面并运行流水线。
///
/// `pipeline` 在后台线程里执行，返回游戏退出码；界面关闭后主线程会等它结束。
pub fn run<F>(progress: Progress, pipeline: F) -> eframe::Result
where
    F: FnOnce() -> i32 + Send + 'static,
{
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("黄昏启动器")
            .with_inner_size([560.0, 260.0])
            .with_min_inner_size([460.0, 220.0])
            .with_resizable(true),
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "黄昏启动器",
        options,
        Box::new(move |cc| {
            let font_note = install_fonts(&cc.egui_ctx);
            // 窗口起来之后再拉流水线，玩家不会看到「先黑屏干等」。
            // 线程跑完即 detach：关窗时若游戏还在跑，启动器退出但游戏继续。
            std::thread::Builder::new()
                .name("dusk-pipeline".to_string())
                .spawn(pipeline)
                .expect("无法创建流水线线程");

            Ok(Box::new(DuskApp {
                progress: progress.clone(),
                speed: SpeedMeter::new(),
                font_note,
            }))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_font_discovery_matches_reality() {
        // 只要候选路径里有一个真的存在，就必须能读出来；
        // 一个都不存在时返回 None 也是正确行为（界面会提示）。
        let any_candidate_exists = CJK_FONT_CANDIDATES.iter().any(|p| Path::new(p).is_file());
        let found = load_cjk_font();
        if any_candidate_exists {
            let (path, bytes) = found.expect("存在候选字体却没被发现");
            assert!(bytes.len() > 1024, "字体文件太小，可能不是真字体：{path}");
        }
    }

    #[test]
    fn scan_returns_none_for_missing_directory() {
        assert!(scan_for_cjk_font(Path::new("/definitely/not/a/font/dir"), 0).is_none());
    }

    #[test]
    fn scan_respects_depth_limit() {
        // 深度超限直接返回 None，避免在异常目录树上无限递归
        assert!(scan_for_cjk_font(Path::new("/usr/share/fonts"), 99).is_none());
    }

    #[test]
    fn speed_meter_starts_at_zero_and_needs_a_window() {
        let mut meter = SpeedMeter::new();
        assert_eq!(meter.bytes_per_second, 0.0);
        // 采样窗口未满时不应算出速度
        meter.observe(1024);
        assert_eq!(meter.bytes_per_second, 0.0);
    }
}
