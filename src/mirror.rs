//! 国内镜像：BMCLAPI + 可选的 Modrinth 路径前缀代理。
//!
//! Phanerite Core 自带 [`Bmclapi`] 实现，覆盖的是**原版链路**：
//! 版本清单、`assets`、`libraries`、Forge/Fabric/NeoForge 的 maven、
//! authlib-injector 等。这条链路恰好是首次安装最慢的部分（几百 MB 的
//! assets 与 libraries），所以枪战服务器启动器的加速收益主要来自它。
//!
//! 但 BMCLAPI **不**代理 `cdn.modrinth.com`——mrpack 里 `files[]` 的
//! mod 本体都挂在那里。因此这里额外支持一条可配置的路径前缀代理，规则是
//! 「原 host 匹配 → 换成代理 host，路径加前缀」，适配
//! `https://mod.mcimirror.top/modrinth` 这一类反代。
//!
//! 组合顺序：先按 Modrinth 规则重写，再交给 BMCLAPI。两者互不重叠
//! （BMCLAPI 不认识 `cdn.modrinth.com`，代理也不认识 mojang 域名），
//! 所以先后顺序不影响正确性；先 modrinth 只是让日志更直观。
//!
//! BMCLAPI 使用声明要求「在使用者的下载界面或其他可视部分标明来源」，
//! 因此 [`Mirror::ATTRIBUTION`] / [`Mirror::NOTICE`] 在启动时会被打印。

use phanerite_core::download::mirror::{Bmclapi, Mirror};
use url::Url;

/// 默认会被路径前缀代理接管的 host。
///
/// 这些都是 mrpack `files[].downloads` 里常见的源。
pub const DEFAULT_PROXY_HOSTS: &[&str] = &[
    "cdn.modrinth.com",
    "api.modrinth.com",
    "github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
];

/// 路径前缀代理。
///
/// 例：`base = https://mod.mcimirror.top/modrinth` 时，
/// `https://cdn.modrinth.com/data/AABBCC/versions/1/x.jar`
/// → `https://mod.mcimirror.top/modrinth/data/AABBCC/versions/1/x.jar`
#[derive(Debug, Clone)]
pub struct PathPrefixProxy {
    base: Url,
    hosts: Vec<String>,
}

impl PathPrefixProxy {
    pub fn new(base: Url) -> Self {
        let hosts = DEFAULT_PROXY_HOSTS.iter().map(|s| s.to_string()).collect();
        Self { base, hosts }
    }

    /// 从字符串构造；不合法时返回 `None`（由调用方决定是报错还是直连）。
    pub fn parse(base: &str) -> Option<Self> {
        Url::parse(base).ok().map(Self::new)
    }

    pub fn base(&self) -> &Url {
        &self.base
    }

    pub fn covers(&self, host: &str) -> bool {
        self.hosts.iter().any(|h| h.eq_ignore_ascii_case(host))
    }

    /// 按规则改写；不匹配则原样返回。
    pub fn resolve(&self, url: &mut Url) {
        let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
            return;
        };
        if !self.covers(&host) {
            return;
        }
        let Some(base_host) = self.base.host_str().map(str::to_owned) else {
            return;
        };

        let prefix = self.base.path().trim_end_matches('/').to_owned();
        let original_path = url.path().to_owned();
        let original_query = url.query().map(str::to_owned);

        let scheme = self.base.scheme().to_owned();
        url.set_scheme(&scheme).ok();
        // `set_host` 对 IP/域名都适用；失败则放弃改写，保持原样直连。
        if url.set_host(Some(&base_host)).is_err() {
            return;
        }
        url.set_port(self.base.port()).ok();
        url.set_path(&format!("{prefix}{original_path}"));
        url.set_query(original_query.as_deref());
    }
}

/// 枪战服务器启动器使用的镜像组合。
pub struct DuskMirror {
    bmclapi: Bmclapi,
    modrinth: Option<PathPrefixProxy>,
    /// 直连模式：所有重写规则一律不生效
    direct: bool,
}

impl DuskMirror {
    /// `modrinth_proxy` 为空表示 mod 文件直连。
    pub fn new(modrinth_proxy: Option<PathPrefixProxy>) -> Self {
        Self {
            bmclapi: Bmclapi,
            modrinth: modrinth_proxy,
            direct: false,
        }
    }

    /// 直连模式：完全不改写 URL。
    ///
    /// 用于境外玩家、或镜像自身故障时的逃逸通道。走直连意味着放弃镜像
    /// 加速，但至少还能把包装上。
    pub fn direct() -> Self {
        Self {
            bmclapi: Bmclapi,
            modrinth: None,
            direct: true,
        }
    }

    pub fn is_direct(&self) -> bool {
        self.direct
    }

    pub fn without_proxy() -> Self {
        Self::new(None)
    }

    pub fn modrinth_proxy(&self) -> Option<&PathPrefixProxy> {
        self.modrinth.as_ref()
    }
}

impl Mirror for DuskMirror {
    const NAME: &str = "BMCLAPI + Modrinth 代理";

    const ATTRIBUTION: &str =
        "BMCLAPI - Minecraft mirror service provided by bangbang93（https://bmclapi2.bangbang93.com）";

    const NOTICE: &str = r#"
BMCLAPI 使用声明：
1. BMCLAPI 下的所有文件，除 BMCLAPI 本身的源码之外，归源站点所有。
2. BMCLAPI 会尽量保证文件的完整性、有效性和实时性，对于使用 BMCLAPI 带来的一切纠纷，与 BMCLAPI 无关。
3. BMCLAPI 和 BMCL 不同，属于非开源项目。
4. 所有使用 BMCLAPI 的程序必须在下载界面或其他可视部分标明来源。
5. 禁止在 BMCLAPI 上二次封装其他协议。
"#;

    fn resolve(&self, url: &mut Url) {
        if self.direct {
            return;
        }
        if let Some(proxy) = &self.modrinth {
            proxy.resolve(url);
        }
        // 原版链路交给 Core 自带的 BMCLAPI 规则。
        self.bmclapi.resolve(url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy() -> PathPrefixProxy {
        PathPrefixProxy::parse("https://mod.mcimirror.top/modrinth").unwrap()
    }

    #[test]
    fn rewrites_modrinth_cdn() {
        let mut url = Url::parse("https://cdn.modrinth.com/data/AABB/versions/1/x.jar").unwrap();
        proxy().resolve(&mut url);
        assert_eq!(url.host_str(), Some("mod.mcimirror.top"));
        assert_eq!(url.path(), "/modrinth/data/AABB/versions/1/x.jar");
        assert_eq!(url.scheme(), "https");
    }

    #[test]
    fn rewrites_github_release() {
        let mut url =
            Url::parse("https://github.com/owner/repo/releases/download/v1/mod.jar").unwrap();
        proxy().resolve(&mut url);
        assert_eq!(url.host_str(), Some("mod.mcimirror.top"));
        assert_eq!(url.path(), "/modrinth/owner/repo/releases/download/v1/mod.jar");
    }

    #[test]
    fn keeps_query_string() {
        let mut url = Url::parse("https://cdn.modrinth.com/data/x/y.jar?token=abc").unwrap();
        proxy().resolve(&mut url);
        assert_eq!(url.query(), Some("token=abc"));
    }

    #[test]
    fn leaves_unrelated_hosts_alone() {
        let mut url = Url::parse("https://example.com/a/b.jar").unwrap();
        proxy().resolve(&mut url);
        assert_eq!(url.host_str(), Some("example.com"));
        assert_eq!(url.path(), "/a/b.jar");
    }

    #[test]
    fn bmclapi_still_handles_vanilla_hosts_through_dusk_mirror() {
        let mirror = DuskMirror::new(Some(proxy()));

        let mut assets = Url::parse("https://resources.download.minecraft.net/ab/abcdef").unwrap();
        mirror.resolve(&mut assets);
        assert_eq!(assets.host_str(), Some("bmclapi2.bangbang93.com"));
        assert_eq!(assets.path(), "/assets/ab/abcdef");

        let mut meta = Url::parse("https://launchermeta.mojang.com/mc/game/version_manifest_v2.json")
            .unwrap();
        mirror.resolve(&mut meta);
        assert_eq!(meta.host_str(), Some("bmclapi2.bangbang93.com"));

        // mod 源同时被代理接管
        let mut mods = Url::parse("https://cdn.modrinth.com/data/x/y.jar").unwrap();
        mirror.resolve(&mut mods);
        assert_eq!(mods.host_str(), Some("mod.mcimirror.top"));
    }

    #[test]
    fn direct_mode_rewrites_nothing() {
        let mirror = DuskMirror::direct();
        assert!(mirror.is_direct());
        for raw in [
            "https://resources.download.minecraft.net/ab/abcdef",
            "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json",
            "https://cdn.modrinth.com/data/x/y.jar",
        ] {
            let mut url = Url::parse(raw).unwrap();
            mirror.resolve(&mut url);
            assert_eq!(url.as_str(), raw, "直连模式不应改写 {raw}");
        }
    }

    #[test]
    fn without_proxy_mod_urls_stay_direct() {
        let mirror = DuskMirror::without_proxy();
        let mut url = Url::parse("https://cdn.modrinth.com/data/x/y.jar").unwrap();
        mirror.resolve(&mut url);
        assert_eq!(url.host_str(), Some("cdn.modrinth.com"));
    }

    #[test]
    fn base_without_trailing_slash_is_normalised() {
        let p = PathPrefixProxy::parse("https://proxy.example/modrinth/").unwrap();
        let mut url = Url::parse("https://cdn.modrinth.com/data/x/y.jar").unwrap();
        p.resolve(&mut url);
        // 不能出现 `//data` 这种双斜杠
        assert_eq!(url.path(), "/modrinth/data/x/y.jar");
    }

    #[test]
    fn base_on_root_path_collapses_cleanly() {
        let p = PathPrefixProxy::parse("https://proxy.example").unwrap();
        let mut url = Url::parse("https://cdn.modrinth.com/data/x/y.jar").unwrap();
        p.resolve(&mut url);
        assert_eq!(url.path(), "/data/x/y.jar");
    }

    #[test]
    fn attribution_is_present_for_bmclapi_terms() {
        // BMCLAPI 声明第 4 条：必须在可视部分标明来源
        assert!(<DuskMirror as Mirror>::ATTRIBUTION.contains("BMCLAPI"));
        assert!(<DuskMirror as Mirror>::ATTRIBUTION.contains("bangbang93"));
        assert!(<DuskMirror as Mirror>::NOTICE.contains("标明来源"));
        assert!(<DuskMirror as Mirror>::NOTICE.contains("BMCLAPI 使用声明"));
    }
}
