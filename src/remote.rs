//! 阶段一：从固定的远端 URI 取回 mrpack。
//!
//! 两个层次，按代价从低到高：
//!
//! 1. **条件请求（快路径）**：上次成功安装后存下的 `ETag` / `Last-Modified`
//!    会带给服务端，回 `304 Not Modified` 就说明远端一个字节都没变，
//!    这一次连包体都不用下。这就是任务里说的「轻量比对」。
//! 2. **流式整包下载**：回 `200` 时把包体流式写到磁盘（**不整包进内存**），
//!    算 SHA512 后按内容寻址落进 `cache/mrpack/<sha512>.mrpack`，
//!    再从文件里读 `modrinth.index.json`。
//!
//! 为什么不只下 `modrinth.index.json`：`overrides/` 就在 ZIP 里，安装阶段
//! 无论如何都需要包体本身。所以命中慢路径时一次拿全，避免二次往返。
//!
//! 包体缓存只保留当前这一份——枪战服务器启动器不养多版本仓库。

use http::{HeaderMap, HeaderValue, StatusCode, header};
use phanerite_core::download::Downloader;
use phanerite_core::download::task::DownloadTask;
use phanerite_core::storage::Storage;
use std::path::{Path, PathBuf};
use url::Url;

use crate::error::{Result, Stage, StageError, StageResult};
use crate::hash;
use crate::mrpack::index::MrpackIndex;
use crate::mrpack::MrpackArchive;
use crate::state::LauncherState;

/// 下载中的临时包体名（同目录，保证 rename 是原子操作）。
const INCOMING_NAME: &str = "incoming.mrpack.part";

/// 一次成功拉取的结果。
#[derive(Debug, Clone)]
pub struct RemotePack {
    /// 远端清单
    pub index: MrpackIndex,
    /// 清单原始 JSON（要原样落到实例根，供下次比对）
    pub index_raw: Vec<u8>,
    /// mrpack 整包 SHA512
    pub mrpack_sha512: String,
    /// 落盘的包体路径
    pub archive_path: PathBuf,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// 是否直接复用了本地缓存（没有重新下载包体）
    pub reused_cache: bool,
    /// 本次是否发生了网络下载
    pub downloaded: bool,
}

impl RemotePack {
    pub fn archive(&self) -> MrpackArchive {
        MrpackArchive::new(self.archive_path.clone())
    }
}

/// 内容寻址的缓存路径。
pub fn cache_path(cache_dir: &Path, sha512: &str) -> PathBuf {
    cache_dir.join(format!("{sha512}.mrpack"))
}

/// 从远端拉取 mrpack。
pub async fn fetch<D: Downloader>(
    uri: &Url,
    cache_dir: &Path,
    storage: &Storage,
    downloader: &D,
    state: &LauncherState,
) -> Result<RemotePack> {
    // 总是先 HEAD：既能在有缓存凭据时拿到 304（零下载），
    // 也能在首次运行时**捕获** ETag / Last-Modified 供下次比对。
    // 少了这一步，第一次安装后就没有校验凭据，之后每次都会整包重下。
    let conditional = conditional_headers(state);
    let had_validators = !conditional.is_empty();

    match downloader.head(uri.clone(), conditional).await {
        Ok(response) if response.status() == StatusCode::NOT_MODIFIED => {
            // 远端未变：用上次缓存的包体重建结果，零下载。
            if had_validators
                && let Ok(pack) = load_cached(cache_dir, state, true)
            {
                return Ok(pack);
            }
            // 缓存不可用（或本就没有凭据却收到 304）：退回完整下载。
        }
        Ok(response) => {
            let etag = header_string(response.headers(), header::ETAG);
            let last_modified = header_string(response.headers(), header::LAST_MODIFIED);
            return download_and_build(uri, cache_dir, storage, downloader, etag, last_modified)
                .await;
        }
        Err(error) => {
            // 服务端不支持 HEAD（405/501）或网络抖动：不致命，直接走完整下载。
            eprintln!("  · 条件 HEAD 不可用（{error}），改为完整下载");
        }
    }

    download_and_build(uri, cache_dir, storage, downloader, None, None).await
}

/// 流式下载包体、按内容寻址落盘、解析清单。
async fn download_and_build<D: Downloader>(
    uri: &Url,
    cache_dir: &Path,
    storage: &Storage,
    downloader: &D,
    etag: Option<String>,
    last_modified: Option<String>,
) -> Result<RemotePack> {
    std::fs::create_dir_all(cache_dir).map_err(|e| {
        StageError::new(
            Stage::RemoteFetch,
            format!("创建缓存目录 {} 失败：{e}", cache_dir.display()),
        )
    })?;

    let incoming = cache_dir.join(INCOMING_NAME);
    let _ = std::fs::remove_file(&incoming);

    // 交给 Core 的 DownloadTask：流式落盘，不把整包读进内存。
    let task = DownloadTask::builder()
        .url(uri.clone())
        .to_path(incoming.clone(), storage)
        .file_name("gunpack.mrpack")
        .build();
    downloader
        .download(task)
        .await
        .stage_ctx(Stage::RemoteFetch, format!("下载 {uri}"))?;

    let sha = hash::sha512_file(&incoming).map_err(|e| {
        StageError::new(
            Stage::RemoteFetch,
            format!("计算包体哈希失败（{}）：{e}", incoming.display()),
        )
    })?;

    let path = cache_path(cache_dir, &sha);
    std::fs::rename(&incoming, &path).map_err(|e| {
        StageError::new(
            Stage::RemoteFetch,
            format!("把包体移动到 {} 失败：{e}", path.display()),
        )
    })?;
    prune_cache(cache_dir, &path);

    build_result(path, false, true, etag, last_modified)
}

/// 用本地缓存重建结果，并重新校验缓存未被破坏。
fn load_cached(
    cache_dir: &Path,
    state: &LauncherState,
    reused_cache: bool,
) -> Result<RemotePack> {
    let Some(sha) = state.mrpack_sha512.clone() else {
        return Err(StageError::new(
            Stage::RemoteFetch,
            "缺少本地 mrpack 缓存记录",
        ));
    };
    let path = cache_path(cache_dir, &sha);
    let actual = hash::sha512_file(&path).map_err(|e| {
        StageError::new(
            Stage::RemoteFetch,
            format!("本地缓存 {} 不可读：{e}", path.display()),
        )
    })?;
    if !actual.eq_ignore_ascii_case(&sha) {
        return Err(StageError::new(
            Stage::RemoteFetch,
            "本地 mrpack 缓存哈希与记录不一致",
        ));
    }
    build_result(
        path,
        reused_cache,
        false,
        state.etag.clone(),
        state.last_modified.clone(),
    )
}

/// 从已落盘的包体解析出清单。
fn build_result(
    archive_path: PathBuf,
    reused_cache: bool,
    downloaded: bool,
    etag: Option<String>,
    last_modified: Option<String>,
) -> Result<RemotePack> {
    let archive = MrpackArchive::new(archive_path.clone());

    let index_raw = archive
        .index_bytes()
        .map_err(|e| StageError::new(Stage::MrpackParse, e.to_string()))?;
    let index = MrpackIndex::parse(&index_raw)
        .map_err(|e| StageError::new(Stage::MrpackParse, e.to_string()))?;
    index
        .validate()
        .map_err(|e| StageError::new(Stage::MrpackParse, e.to_string()))?;

    // overrides 条目名同样来自远端，在下载任何东西之前先扫一遍：
    // 带 `../` 的条目要在这里就被拒，而不是等装完再炸。
    archive
        .override_paths()
        .map_err(|e| StageError::new(Stage::MrpackParse, e.to_string()))?;

    // 包体是按 `<sha512>.mrpack` 内容寻址落盘的，文件名本身就是哈希；
    // 只有当文件名不像 SHA512 时才真的重算一遍（避免对大包重复全量哈希）。
    let stem = archive_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mrpack_sha512 = if stem.len() == 128 && stem.chars().all(|c| c.is_ascii_hexdigit()) {
        stem
    } else {
        hash::sha512_file(&archive_path).map_err(|e| {
            StageError::new(
                Stage::RemoteFetch,
                format!("计算包体哈希失败（{}）：{e}", archive_path.display()),
            )
        })?
    };

    Ok(RemotePack {
        index,
        index_raw,
        mrpack_sha512,
        archive_path,
        etag,
        last_modified,
        reused_cache,
        downloaded,
    })
}

fn conditional_headers(state: &LauncherState) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(etag) = &state.etag
        && let Ok(value) = HeaderValue::from_str(etag)
    {
        headers.insert(header::IF_NONE_MATCH, value);
    }
    if let Some(last_modified) = &state.last_modified
        && let Ok(value) = HeaderValue::from_str(last_modified)
    {
        headers.insert(header::IF_MODIFIED_SINCE, value);
    }
    headers
}

fn header_string(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// 只保留当前这一份包体。
fn prune_cache(cache_dir: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep || !path.is_file() {
            continue;
        }
        let is_archive = path.extension().map(|e| e == "mrpack").unwrap_or(false);
        let is_partial = path.extension().map(|e| e == "part").unwrap_or(false);
        if is_archive || is_partial {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_path_is_content_addressed() {
        let dir = Path::new("/tmp/cache");
        assert_eq!(
            cache_path(dir, "abc123"),
            PathBuf::from("/tmp/cache/abc123.mrpack")
        );
    }

    #[test]
    fn prune_keeps_only_current_archive() {
        let dir = std::env::temp_dir().join(format!("dusk-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let keep = dir.join("keep.mrpack");
        let stale = dir.join("stale.mrpack");
        let partial = dir.join(INCOMING_NAME);
        let other = dir.join("notes.txt");
        std::fs::write(&keep, b"a").unwrap();
        std::fs::write(&stale, b"b").unwrap();
        std::fs::write(&partial, b"c").unwrap();
        std::fs::write(&other, b"d").unwrap();

        prune_cache(&dir, &keep);

        assert!(keep.exists());
        assert!(!stale.exists());
        assert!(!partial.exists());
        // 非 mrpack / part 文件不归它管
        assert!(other.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn conditional_headers_are_empty_without_state() {
        let state = LauncherState::default();
        assert!(conditional_headers(&state).is_empty());
    }

    #[test]
    fn conditional_headers_carry_validators() {
        let state = LauncherState {
            etag: Some("\"v1\"".into()),
            last_modified: Some("Wed, 21 Oct 2026 07:28:00 GMT".into()),
            ..Default::default()
        };
        let headers = conditional_headers(&state);
        assert_eq!(
            headers.get(header::IF_NONE_MATCH).unwrap().to_str().unwrap(),
            "\"v1\""
        );
        assert_eq!(
            headers
                .get(header::IF_MODIFIED_SINCE)
                .unwrap()
                .to_str()
                .unwrap(),
            "Wed, 21 Oct 2026 07:28:00 GMT"
        );
    }
}
