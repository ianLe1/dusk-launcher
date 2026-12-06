# 本地补丁说明

`vendor/` 下是两个打了最小补丁的 crates.io 源码副本：

| 目录 | 上游版本 | 补丁数 |
|---|---|---|
| `phanerite-core` | 0.1.1 | 1 |
| `trillium-http` | 1.8.2 | 1 |

两处补丁都是在**实测完整安装链路**时暴露的：不修则任何一次真实安装都无法完成。
通过 `Cargo.toml` 的 `[patch.crates-io]` 生效，上游修复后应删除整个 `vendor/` 目录与对应配置段。

所有改动点都带 `[dusk-patch]` 注释，可用 `grep -rn "dusk-patch" vendor/` 定位。

---

## 补丁 1：10 MiB 响应体上限（`vendor/trillium-http`）

### 症状

任何超过 10 MiB 的单个文件下载失败：

```text
core:minecraft/sounds/music/game/an_ordinary_day.ogg: IO error: content too long
core:com.ibm.icu:icu4j:71.1: IO error: content too long
```

受影响的是原版客户端 jar、Java 运行时压缩包、原版音乐资源（14 MiB 起）、
以及所有超过 10 MiB 的 mod——枪械模型和音效包经常超过这个尺寸。

### 根因

`trillium-http` 的 `HttpConfig::DEFAULT` 把 `received_body_max_len` 定为 10 MiB。
这个上限同时作用于**客户端读取响应体**，于是「下载一个大文件」被判为
`Unsupported: content too long`。

先试过在调用侧用 `ResponseBody::set_max_len(u64::MAX)` 逐响应解除，
对**流式下载路径无效**（实测仍然失败），因此改为直接修默认值。

### 改动

`vendor/trillium-http/src/http_config.rs`：

```rust
// 改前
received_body_max_len: 10 * MB as u64,
// 改后
received_body_max_len: u64::MAX,
```

### 验证

```bash
cargo run --example probe_body_limit   # RawDownloader::get 路径
cargo run --example probe_big_task     # DownloadTask 流式路径（14 MiB 资源）
```

打补丁前两者都报 `content too long`；打完后分别返回 `OK bytes=51365485`
与 `OK size=14770387`。

---

## 补丁 2：解压丢失 Unix 权限位（`vendor/phanerite-core`）

### 症状

Zulu JRE 解压后 `bin/java` 不可执行，`JavaManager::get_or_install` 装完探测
版本时执行失败，该运行时不被登记，最终返回 `Failed to install java`：

```text
$ ls -l bin/java
-rw-r--r-- 1 lee lee 18344 bin/java
$ ./bin/java -version
bash: ./bin/java: 权限不够
```

也就是说 **Java 装得上、但永远用不了**。Windows 无此问题，只在 Unix 暴露。

### 根因

`download/extract.rs` 写条目时完全忽略归档里记录的权限位：

```rust
// 改前：没有 mode 参数
extract_entry(entry, &dest, bucket.as_deref(), &linker)?;
```

`File::create` 在 Unix 上建出的是 `0644`，可执行位丢失。

### 改动

`extract_entry` 增加 `mode: Option<u32>` 参数，写入完成后应用权限：

```rust
apply_mode(dest, mode);

#[cfg(unix)]
fn apply_mode(dest: &Path, mode: Option<u32>) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        // 只取 0o777，避免把 setuid/setgid 从归档里带进来
        let _ = fs::set_permissions(dest, fs::Permissions::from_mode(mode & 0o777));
    }
}
```

`mode` 来源：tar 用 `entry.header().mode()`，ZIP 用 `entry.unix_mode()`。

### 验证

```bash
ls -l dusk-data/game/runtime/*/bin/java     # 应为 -rwxr-xr-x
dusk-data/game/runtime/*/bin/java -version  # 正常输出版本信息
```

---

## 许可

`phanerite-core` 与 `trillium-http` 均为 MIT OR Apache-2.0（各目录保留原许可文件）。
这些补丁同样以这两个许可发布。
