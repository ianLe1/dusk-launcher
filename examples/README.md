# 诊断示例

用来验证 `vendor/` 下两处补丁是否生效，也可作为排查「下载大文件失败」的入口。

| 示例 | 覆盖的代码路径 |
|---|---|
| `probe_body_limit.rs` | `Downloader::get`（一次性响应，如 `modrinth.index.json`） |
| `probe_big_task.rs` | `Downloader::download`（流式落盘的 `DownloadTask`） |

```bash
cargo run --example probe_body_limit
# 打补丁前：大文件(60MB): FAIL HTTP error: Received body too long. Maximum 10485760 bytes
# 打补丁后：大文件(60MB): OK status=200 OK bytes=51365485

cargo run --example probe_big_task
# 打补丁前：FAIL IO error: content too long
# 打补丁后：OK size=14770387
```

两处失败都来自 `trillium-http` 默认 10 MiB 的响应体上限，说明见 `vendor/DUSK-PATCHES.md`。
