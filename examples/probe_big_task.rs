//! 临时探针：验证 DownloadTask 下载 >10MiB 文件。
use phanerite_core::download::Downloader;
use phanerite_core::download::downloader::RawDownloader;
use phanerite_core::download::task::DownloadTask;
use phanerite_core::storage::Storage;
use url::Url;

fn main() {
    pollster::block_on(async {
        let dir = std::env::temp_dir().join("dusk-probe-big-task");
        let _ = std::fs::remove_dir_all(&dir);
        let storage = Storage::new(&dir).await.unwrap();
        let d = RawDownloader::builder()
            .concurrency(std::num::NonZeroU8::new(4).unwrap())
            .build()
            .await
            .unwrap();
        let url = Url::parse(
            "https://resources.download.minecraft.net/fb/fb47d8c0ba3756e2c5066fcd865e866fa209ae2d",
        )
        .unwrap();
        let target = dir.join("big.ogg");
        let task = DownloadTask::builder()
            .url(url)
            .to_path(target.clone(), &storage)
            .file_name("big.ogg")
            .build();
        match d.download(task).await {
            Ok(()) => println!(
                "OK size={}",
                std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0)
            ),
            Err(e) => println!("FAIL {e}"),
        }
    })
}
