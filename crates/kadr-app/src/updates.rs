use std::time::Duration;

use gpui::{App, WeakEntity};
use kadr_ui::{KadrView, OpenRelease};
use reqwest::{Client, Url};
use semver::{Prerelease, Version};
use serde::Deserialize;

const API: &str = "https://api.github.com/repos/mkrdnk/kadr/releases";
const RELEASES: &str = "https://github.com/mkrdnk/kadr/releases/tag/";
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
struct Update {
    version: Version,
    tag: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

pub fn check(view: WeakEntity<KadrView>, cx: &App) {
    let lookup = cx.background_executor().spawn(async {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let update = runtime.block_on(async {
            let client = Client::builder()
                .user_agent(concat!("Kadr/", env!("CARGO_PKG_VERSION")))
                .build()
                .ok()?;
            let current = Version::parse(env!("CARGO_PKG_VERSION")).ok()?;
            latest(&client, API, &current, TIMEOUT).await
        });
        runtime.shutdown_background();
        update
    });
    cx.spawn(async move |cx| {
        if let Some(update) = lookup.await {
            // Only valid SemVer tags reach this point, so the tag is one URL segment.
            let url = format!("{RELEASES}{}", update.tag);
            let _ = cx.update(|cx| {
                if let Some(view) = view.upgrade() {
                    cx.on_action(move |_: &OpenRelease, cx| cx.open_url(&url));
                    view.update(cx, |view, cx| {
                        view.show_release(update.version.to_string(), cx);
                    });
                }
            });
        }
    })
    .detach();
}

async fn latest(
    client: &Client,
    api: &str,
    current: &Version,
    timeout: Duration,
) -> Option<Update> {
    tokio::time::timeout(timeout, list(client, api, current))
        .await
        .ok()?
}

async fn list(client: &Client, api: &str, current: &Version) -> Option<Update> {
    let api = Url::parse(api).ok()?;
    let allow_prereleases = !current.pre.is_empty();
    let current_order = precedence(current.clone());
    let mut best = None::<(Version, Update)>;
    for page in 1.. {
        let mut url = api.clone();
        url.query_pairs_mut()
            .append_pair("per_page", "100")
            .append_pair("page", &page.to_string());
        let response = client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let has_next = response
            .headers()
            .get_all(reqwest::header::LINK)
            .iter()
            .filter_map(|header| header.to_str().ok())
            .any(|header| header.split(',').any(|link| link.contains("rel=\"next\"")));
        for release in response.json::<Vec<Release>>().await.ok()? {
            if release.draft {
                continue;
            }
            let tag = release.tag_name;
            let Ok(version) = Version::parse(tag.strip_prefix('v').unwrap_or(&tag)) else {
                continue;
            };
            if !allow_prereleases && (release.prerelease || !version.pre.is_empty()) {
                continue;
            }
            let order = precedence(version.clone());
            if order.cmp_precedence(&current_order).is_gt()
                && best
                    .as_ref()
                    .is_none_or(|(previous, _)| order.cmp_precedence(previous).is_gt())
            {
                best = Some((order, Update { version, tag }));
            }
        }
        if !has_next {
            break;
        }
    }
    best.map(|(_, update)| update)
}

fn precedence(mut version: Version) -> Version {
    // Compare compact tags such as alpha09 and beta10 by their numeric suffix.
    let mut identifiers = version.pre.splitn(2, '.');
    let first = identifiers.next().unwrap_or_default();
    if let Some((stage, number)) = ["alpha", "beta"]
        .into_iter()
        .find_map(|stage| first.strip_prefix(stage).map(|number| (stage, number)))
        && !number.is_empty()
        && number.bytes().all(|digit| digit.is_ascii_digit())
    {
        let digits = number.trim_start_matches('0');
        let digits = if digits.is_empty() { "0" } else { digits };
        let mut normalized = format!("{stage}.{digits}");
        if let Some(rest) = identifiers.next() {
            normalized.push('.');
            normalized.push_str(rest);
        }
        version.pre = Prerelease::new(&normalized).expect("normalized prerelease identifier");
    }
    version
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::Instant,
    };

    fn serve(pages: &[&str], current: &str) -> Option<Update> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = format!("http://{}/releases", listener.local_addr().unwrap());
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                for (index, json) in pages.iter().enumerate() {
                    let deadline = Instant::now() + TIMEOUT;
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(error)
                                if error.kind() == std::io::ErrorKind::WouldBlock
                                    && Instant::now() < deadline =>
                            {
                                thread::sleep(Duration::from_millis(5));
                            }
                            Err(error) => panic!("missing API request: {error}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    assert!(line.contains(&format!("page={}", index + 1)));
                    while line != "\r\n" {
                        line.clear();
                        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    }
                    let next = if index + 1 < pages.len() {
                        "Link: </releases?page=2>; rel=\"next\"\r\n"
                    } else {
                        ""
                    };
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\n{next}Content-Length: {}\r\nConnection: close\r\n\r\n{json}",
                        json.len(),
                    )
                    .unwrap();
                }
            });
            let update = lookup(&api, current, TIMEOUT);
            server.join().unwrap();
            update
        })
    }

    fn lookup(api: &str, current: &str, timeout: Duration) -> Option<Update> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let client = Client::builder().no_proxy().build().unwrap();
                latest(&client, api, &Version::parse(current).unwrap(), timeout).await
            })
    }

    #[test]
    fn beta_picks_highest_numeric_beta_across_pages_and_skips_drafts_and_bad_tags() {
        let pages = [
            r#"[
                {"tag_name":"v0.1.0-beta9","draft":false,"prerelease":true},
                {"tag_name":"v9.0.0","draft":true,"prerelease":false},
                {"tag_name":"latest","draft":false,"prerelease":false}
            ]"#,
            r#"[{"tag_name":"v0.1.0-beta10","draft":false,"prerelease":true}]"#,
        ];
        let update = serve(&pages, "0.1.0-beta01").unwrap();
        assert_eq!(update.tag, "v0.1.0-beta10");
        assert!(serve(&pages, "0.1.0-beta010").is_none());
    }

    #[test]
    fn alpha_picks_highest_numeric_alpha_and_beta_can_upgrade_to_newer_alpha() {
        let releases = [r#"[
            {"tag_name":"v0.2.0-alpha10","draft":false,"prerelease":true},
            {"tag_name":"v0.2.0-alpha9","draft":false,"prerelease":true},
            {"tag_name":"v0.1.0","draft":false,"prerelease":false}
        ]"#];
        for current in ["0.2.0-alpha09", "0.1.0-beta99"] {
            assert_eq!(serve(&releases, current).unwrap().tag, "v0.2.0-alpha10");
        }
        assert!(serve(&releases, "0.2.0-alpha010").is_none());
        assert_eq!(serve(&releases, "0.0.9").unwrap().tag, "v0.1.0");
    }

    #[test]
    fn stable_build_filters_prereleases_and_preview_builds_can_upgrade_to_stable() {
        let previews = r#"[
            {"tag_name":"0.2.0-beta01","draft":false,"prerelease":true},
            {"tag_name":"0.2.0-rc.1","draft":false,"prerelease":false},
            {"tag_name":"0.1.0","draft":false,"prerelease":false}
        ]"#;
        let flagged = r#"[{"tag_name":"0.3.0","draft":false,"prerelease":true}]"#;
        assert!(serve(&[previews, flagged], "0.1.0").is_none());
        for current in ["0.2.0-alpha01", "0.2.0-beta01"] {
            assert_eq!(serve(&[previews], current).unwrap().tag, "0.2.0-rc.1");
        }
        let releases = [r#"[
            {"tag_name":"0.1.0-beta99","draft":false,"prerelease":true},
            {"tag_name":"0.1.0","draft":false,"prerelease":false}
        ]"#];
        for current in ["0.1.0-alpha01", "0.1.0-beta01", "0.1.0-rc.1", "0.0.9"] {
            assert_eq!(serve(&releases, current).unwrap().tag, "0.1.0");
        }
    }

    #[test]
    fn unreachable_and_unresponsive_api_are_silent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = format!("http://{}/releases", listener.local_addr().unwrap());
        assert!(lookup(&api, "0.1.0-beta01", Duration::from_millis(100)).is_none());
        drop(listener);
        assert!(lookup(&api, "0.1.0-beta01", TIMEOUT).is_none());
    }
}
