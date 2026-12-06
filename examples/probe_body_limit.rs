//! 临时探针：确认 RawDownloader 对 >10MB 响应的行为。
use http::HeaderMap;
use phanerite_core::download::Downloader;
use phanerite_core::download::downloader::RawDownloader;
use url::Url;

fn main() {
    pollster::block_on(async {
        let d = RawDownloader::builder().build().await.unwrap();
        for (label, url) in [
            ("小文件(4KB)", "https://api.azul.com/metadata/v1/zulu/packages/?java_version=17&os=linux&arch=x64&java_package_type=jre&javafx_bundled=false&release_status=ga&availability_types=CA&certifications=tck&latest=true"),
            ("大文件(~60MB)", "https://cdn.azul.com/zulu/bin/zulu17.70.203-ca-crac-jre17.0.21.1.1-linux_musl_x64.tar.gz"),
        ] {
            let url = Url::parse(url).unwrap();
            match d.get(url, HeaderMap::new()).await {
                Ok(resp) => println!("{label}: OK status={} bytes={}", resp.status(), resp.into_body().len()),
                Err(e) => println!("{label}: FAIL {e}"),
            }
        }
    })
}
