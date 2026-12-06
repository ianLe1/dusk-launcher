//! 启动器的编译期固定配置。
//!
//! 枪战服务器的整合包由服主统一分发，玩家端**没有选择权**，所以远端地址
//! 直接编译进来，不读本地配置——避免玩家把地址改到别处，装出一份和服务端
//! 不一致的包。

use std::num::NonZeroU8;
use url::Url;

/// 编译期固定的远端 mrpack 下载地址。
///
/// 正式发布时必须替换成服主自己的分发地址。留 `example.invalid` 是**有意**
/// 的：默认值一定拉不到包，启动器会明确报 `阶段一` 失败，而不是悄悄装出
/// 一份错的整合包。
pub const REMOTE_MRPACK_URI: &str = "https://example.invalid/dusk/gunpack.mrpack";

/// HTTP `User-Agent`。
pub const USER_AGENT: &str = "DuskLauncher/0.1 (+mc-gun-server)";

/// 下载并发度。
///
/// 枪战服务器的痛点是「集合点名时全员卡在启动器」，所以默认从 Core 的 32
/// 下调到 **16**，而不是 1——但仍然明显高于串行。
///
/// 为什么不是更高：`RawDownloader` 的缓冲池默认只有 `small_parallelism = 16`
/// 个 128 KiB 缓冲，并发超过 16 时多出来的任务只是在等缓冲，并不会真的更快。
/// 更关键的是实测发现：在本机网络下把并发拉到 32 下 smallfile（assets）时
/// 会出现整体停滞（30 秒零进展），降到 8 则恢复正常（约 3.5 文件/秒）。
/// 所以默认取 16，既用满缓冲池又不压垮链路；链路好时可用 `--concurrency` 上调。
pub const DOWNLOAD_CONCURRENCY: u8 = 16;

/// 单个文件的 SHA 校验失败后的重试次数（不含首次）。
pub const FILE_VERIFY_RETRIES: usize = 2;

/// 启动前完整性检查最多重试轮数。
pub const INTEGRITY_ROUNDS: usize = 2;

/// 实例目录名前缀。
///
/// 带前缀的目录才是启动器自己管理的；清理旧版本时只删这一类，
/// 绝不碰用户自己建的实例。
pub const INSTANCE_ID_PREFIX: &str = "dusk-";

/// 启动器状态文件名（相对数据根）。
pub const STATE_FILE: &str = "launcher-state.json";

/// mrpack 文件缓存目录（相对数据根）。
pub const MRPACK_CACHE_DIR: &str = "cache/mrpack";

/// 实例根目录下保存的 mrpack 清单副本名。
///
/// 版本检测要「读取本地已安装实例的 `modrinth.index.json` 中的 versionId」，
/// 因此安装时把包内清单原样落到实例根，供下次比对。
pub const INSTALLED_INDEX_NAME: &str = "modrinth.index.json";

/// 默认离线账号名。
pub const DEFAULT_OFFLINE_USERNAME: &str = "Player";

/// 外置登录（authlib-injector / Yggdrasil）地址。
///
/// `None` 表示走离线账号。枪战服务器若使用 LittleSkin 之类的外置登录，
/// 在这里填上 Yggdrasil API 根地址。
pub const AUTHLIB_SERVER: Option<&str> = None;

/// 无外置登录时，启动器不做正版登录。
pub const USE_MICROSOFT_ACCOUNT: bool = false;

/// 下载并发度转成 `NonZeroU8`。
pub fn concurrency() -> NonZeroU8 {
    NonZeroU8::new(DOWNLOAD_CONCURRENCY).expect("DOWNLOAD_CONCURRENCY 必须非零")
}

/// 解析编译期固定的远端地址。
///
/// 常量写错属于构建期问题，这里 panic 而不是静默降级。
pub fn remote_mrpack_uri() -> Url {
    Url::parse(REMOTE_MRPACK_URI)
        .unwrap_or_else(|e| panic!("REMOTE_MRPACK_URI 不合法（{REMOTE_MRPACK_URI}）：{e}"))
}

/// Modrinth / GitHub 源的重写前缀（可选）。
///
/// BMCLAPI **不**代理 `cdn.modrinth.com`，所以 mod 本体要走另一条线路。
/// 服主自建或使用第三方代理时通过命令行 `--modrinth-mirror` 传入，例如
/// `https://mod.mcimirror.top/modrinth`。为空则直连。
pub const MODRINTH_MIRROR_ENV: &str = "DUSK_MODRINTH_MIRROR";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardcoded_uri_is_parseable() {
        let url = remote_mrpack_uri();
        assert_eq!(url.scheme(), "https");
        assert!(url.path().ends_with(".mrpack"), "{url}");
    }

    #[test]
    fn concurrency_is_nonzero() {
        assert_eq!(concurrency().get(), DOWNLOAD_CONCURRENCY);
    }

    #[test]
    fn instance_prefix_has_no_path_separator() {
        assert!(!INSTANCE_ID_PREFIX.contains('/'));
        assert!(!INSTANCE_ID_PREFIX.contains('\\'));
    }
}
