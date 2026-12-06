//! 进度状态：控制台与 GUI 共用同一份快照。
//!
//! 启动器的流水线跑在后台线程上，界面只是这份快照的一个视图。这样同一套
//! 流程既能以纯文本运行（服务器、CI、`--console`），也能挂上 egui 窗口，
//! 不需要为两种形态各写一遍编排。
//!
//! 快照用 `Mutex` 保护：写入频率是「每个下载轮询 250 ms 一次」，读取频率是
//! 「界面每帧一次」，竞争可以忽略。

use crate::error::{Stage, StageError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 控制台模式下的下载进度打印间隔。
const CONSOLE_DOWNLOAD_INTERVAL: Duration = Duration::from_secs(3);

/// 界面保留的最近日志条数。
const RECENT_LIMIT: usize = 8;

/// 某一时刻的进度快照。
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// 当前阶段
    pub stage: Option<Stage>,
    /// 阶段标题（如「[2/4] 安装并校验整合包」）
    pub headline: String,
    /// 最近一条细节
    pub detail: String,
    /// 已下载字节
    pub bytes_done: u64,
    /// 待下载总字节（未知时为 0）
    pub bytes_total: u64,
    /// 已完成任务数
    pub files_finished: usize,
    /// 正在下载的任务数
    pub files_inflight: usize,
    /// 已登记的任务总数
    pub files_known: usize,
    /// 失败信息（阶段 + 原因）
    pub error: Option<(Stage, String)>,
    /// 流程是否结束
    pub done: bool,
    /// 游戏退出码（走到最后才有）
    pub exit_code: Option<i32>,
    /// 最近的若干条日志
    pub recent: Vec<String>,
}

impl Snapshot {
    /// 下载完成比例，0.0..=1.0。总字节未知时返回 `None`。
    pub fn fraction(&self) -> Option<f32> {
        if self.bytes_total == 0 {
            return None;
        }
        Some((self.bytes_done as f32 / self.bytes_total as f32).clamp(0.0, 1.0))
    }

    /// 是否有失败。
    pub fn failed(&self) -> bool {
        self.error.is_some()
    }
}

/// 流水线向外界汇报进度的句柄。
///
/// `console` 为真时，每次汇报同时打到标准输出——这就是原来的纯文本行为。
#[derive(Clone)]
pub struct Progress {
    inner: Arc<Mutex<Snapshot>>,
    console: bool,
    last_download_print: Arc<Mutex<Option<Instant>>>,
}

impl Progress {
    /// `console` 为真时同步打印到标准输出。
    pub fn new(console: bool) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Snapshot::default())),
            console,
            last_download_print: Arc::new(Mutex::new(None)),
        }
    }

    /// 是否为控制台模式（决定失败信息由谁打印）。
    pub fn is_console(&self) -> bool {
        self.console
    }

    /// 当前快照。
    pub fn snapshot(&self) -> Snapshot {
        self.inner
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    fn update(&self, f: impl FnOnce(&mut Snapshot)) {
        if let Ok(mut guard) = self.inner.lock() {
            f(&mut guard);
        }
    }

    /// 进入一个新阶段。
    pub fn section(&self, stage: Stage, headline: impl Into<String>) {
        let headline = headline.into();
        if self.console {
            println!("\n{headline}");
        }
        self.update(|s| {
            s.stage = Some(stage);
            s.headline = headline.clone();
            s.detail.clear();
            push_recent(s, headline);
        });
    }

    /// 一条细节信息。
    pub fn note(&self, message: impl Into<String>) {
        let message = message.into();
        if self.console {
            println!("  · {message}");
        }
        self.update(|s| {
            s.detail = message.clone();
            push_recent(s, message);
        });
    }

    /// 下载进度（由轮询线程写入）。
    pub fn download(
        &self,
        bytes_done: u64,
        bytes_total: u64,
        files_finished: usize,
        files_inflight: usize,
        files_known: usize,
    ) {
        self.update(|s| {
            s.bytes_done = bytes_done;
            s.bytes_total = bytes_total;
            s.files_finished = files_finished;
            s.files_inflight = files_inflight;
            s.files_known = files_known;
        });

        if self.console {
            self.print_download_throttled(bytes_done, bytes_total, files_finished, files_known);
        }
    }

    fn print_download_throttled(
        &self,
        bytes_done: u64,
        bytes_total: u64,
        files_finished: usize,
        files_known: usize,
    ) {
        let Ok(mut guard) = self.last_download_print.lock() else {
            return;
        };
        let now = Instant::now();
        let due = guard
            .map(|last| now.duration_since(last) >= CONSOLE_DOWNLOAD_INTERVAL)
            .unwrap_or(true);
        if !due {
            return;
        }
        *guard = Some(now);
        let done_mib = bytes_done as f64 / 1048576.0;
        let total_mib = bytes_total as f64 / 1048576.0;
        if bytes_total > 0 {
            println!(
                "  · 下载中：{files_finished}/{files_known} 个任务，{done_mib:.1} / {total_mib:.1} MiB（{:.0}%）",
                (bytes_done as f64 / bytes_total as f64 * 100.0).min(100.0)
            );
        } else {
            println!("  · 下载中：{files_finished}/{files_known} 个任务，{done_mib:.1} MiB");
        }
    }

    /// 记录失败（不会额外打印，控制台路径由调用方统一输出）。
    pub fn fail(&self, error: &StageError) {
        self.update(|s| {
            s.error = Some((error.stage, error.reason.clone()));
            s.done = true;
        });
    }

    /// 流程结束。
    pub fn finish(&self, exit_code: Option<i32>) {
        self.update(|s| {
            s.done = true;
            s.exit_code = exit_code;
        });
    }
}

fn push_recent(s: &mut Snapshot, message: String) {
    s.recent.push(message);
    if s.recent.len() > RECENT_LIMIT {
        s.recent.remove(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_and_note_accumulate_into_snapshot() {
        let p = Progress::new(false);
        p.section(Stage::FileDownload, "[2/4] 安装");
        p.note("清单声明 45 个文件");
        let s = p.snapshot();
        assert_eq!(s.stage, Some(Stage::FileDownload));
        assert_eq!(s.headline, "[2/4] 安装");
        assert_eq!(s.detail, "清单声明 45 个文件");
        assert!(!s.done);
    }

    #[test]
    fn fraction_is_clamped_and_none_when_total_unknown() {
        let p = Progress::new(false);
        p.download(0, 0, 0, 0, 0);
        assert_eq!(p.snapshot().fraction(), None);

        p.download(50, 100, 1, 2, 3);
        assert_eq!(p.snapshot().fraction(), Some(0.5));

        // 超额（部分文件大小未知）不能超过 100%
        p.download(200, 100, 1, 0, 1);
        assert_eq!(p.snapshot().fraction(), Some(1.0));
    }

    #[test]
    fn download_stats_are_visible() {
        let p = Progress::new(false);
        p.download(1024, 4096, 3, 2, 10);
        let s = p.snapshot();
        assert_eq!((s.bytes_done, s.bytes_total), (1024, 4096));
        assert_eq!((s.files_finished, s.files_inflight, s.files_known), (3, 2, 10));
    }

    #[test]
    fn failure_marks_done_with_stage_and_reason() {
        let p = Progress::new(false);
        p.fail(&StageError::new(Stage::Verification, "mods/a.jar SHA512 不匹配"));
        let s = p.snapshot();
        assert!(s.failed());
        assert!(s.done);
        let (stage, reason) = s.error.unwrap();
        assert_eq!(stage, Stage::Verification);
        assert!(reason.contains("SHA512"));
    }

    #[test]
    fn recent_log_is_bounded() {
        let p = Progress::new(false);
        for i in 0..(RECENT_LIMIT * 2) {
            p.note(format!("第 {i} 条"));
        }
        let s = p.snapshot();
        assert_eq!(s.recent.len(), RECENT_LIMIT);
        // 保留的是最新的那些
        assert!(s.recent.last().unwrap().contains(&format!("第 {}", RECENT_LIMIT * 2 - 1)));
    }

    #[test]
    fn clone_shares_the_same_snapshot() {
        let p = Progress::new(false);
        let q = p.clone();
        q.note("来自副本");
        assert_eq!(p.snapshot().detail, "来自副本");
    }
}
