use std::net::IpAddr;
use std::time::Duration;

use reqwest::Url;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::markdown::from_html;
use super::preflight::{Preflight, Stopped};
use super::{Budget, Ending, Failure, Page, Retrieved, Tier, retrieve};

fn markdown(html: &str) -> String {
    let base = Url::parse("https://docs.example/guide/intro.html").unwrap();
    from_html(html, &base).text
}

#[test]
fn headings_keep_their_level() {
    let text = markdown("<h1>Install</h1><p>First.</p><h3 class=\"x\">On <em>Linux</em></h3>");
    assert!(text.starts_with("# Install\n\nFirst."), "{text}");
    assert!(text.contains("\n\n### On *Linux*"), "{text}");
}

#[test]
fn a_link_keeps_its_address_resolved_against_the_page() {
    let text = markdown(
        "<p>See <a class=\"x\" href=\"../api/run.html?a=1&amp;b=2\">the <b>API</b></a> \
         and <a href='https://other.example/x'>this</a>.</p>",
    );
    assert!(
        text.contains("[the **API**](https://docs.example/api/run.html?a=1&b=2)"),
        "{text}"
    );
    assert!(text.contains("[this](https://other.example/x)"), "{text}");
}

#[test]
fn a_link_that_is_not_http_keeps_only_its_text() {
    let text = markdown(
        "<a href=\"javascript:steal()\">click</a> <a href=\"mailto:a@b.example\">mail</a> \
         <a href=\"data:text/html,x\">data</a>",
    );
    assert_eq!(text, "click mail data");
}

#[test]
fn a_link_cannot_close_its_own_address_early() {
    let text = markdown("<a href=\"https://a.example/x) [evil](https://evil.example/\">t</a>");
    assert_eq!(text.matches("](").count(), 1, "{text}");
    assert!(!text.contains("(https://evil.example"), "{text}");
}

#[test]
fn lists_become_dashes() {
    let text = markdown("<ul><li>one</li><li>two <strong>bold</strong></li></ul>");
    assert_eq!(text, "- one\n- two **bold**");
}

#[test]
fn a_code_block_keeps_its_spacing_and_its_angle_brackets() {
    let text = markdown(
        "<p>Run:</p><pre><code class=\"rust\">fn main() {\n\n    let a = Vec::&lt;u8&gt;::new();\n}</code></pre><p>Use <code>cargo run</code>.</p>",
    );
    let block = "```\nfn main() {\n\n    let a = Vec::<u8>::new();\n}\n```";
    assert!(text.contains(block), "{text}");
    assert!(text.contains("Use `cargo run`."), "{text}");
}

#[test]
fn scripts_styles_and_comments_are_dropped() {
    let text = markdown(
        "<head><style>p{}</style></head><script>evil()</script><!-- hidden --><p>shown</p>\
         <noscript>off</noscript>",
    );
    assert_eq!(text, "shown");
}

#[test]
fn the_title_comes_from_the_head() {
    let base = Url::parse("https://docs.example/").unwrap();
    let page = "<html><head><title> Guide &amp; \n Reference </title></head><p>x</p></html>";
    assert_eq!(
        from_html(page, &base).title.as_deref(),
        Some("Guide & Reference")
    );
    assert_eq!(from_html("<p>x</p>", &base).title, None);
    assert_eq!(from_html("<title> </title>", &base).title, None);
}

#[test]
fn a_page_cannot_repeat_a_code_block_by_naming_its_place() {
    let text = markdown("<pre>secret</pre><p>&#0;0&#0; \u{0}0\u{0}</p>");
    assert_eq!(text.matches("secret").count(), 1, "{text}");
}

fn local() -> Preflight {
    Preflight::allowing(|ip| ip == IpAddr::from([127, 0, 0, 1]))
}

async fn serve(route: &str, response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path(route))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

fn at(server: &MockServer, route: &str) -> Url {
    Url::parse(&format!("{}{route}", server.uri())).unwrap()
}

async fn page(server: &MockServer, route: &str, budget: &Budget) -> Page {
    match retrieve(local(), at(server, route), budget).await.unwrap() {
        Retrieved::Page(page) => page,
        other @ Retrieved::Elsewhere { .. } => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_page_comes_back_with_its_title_address_tier_and_time() {
    let html = "<html><head><title>Guide</title></head><h1>Start</h1></html>";
    let server = serve(
        "/a",
        ResponseTemplate::new(200).set_body_raw(html, "text/html"),
    )
    .await;
    let before = chrono::Utc::now();
    let page = page(&server, "/a", &Budget::PAGE).await;
    assert_eq!((page.status, page.ending()), (200, Ending::Ok));
    assert_eq!(page.title.as_deref(), Some("Guide"));
    assert_eq!(page.text, "# Start");
    assert_eq!((page.tier, page.truncated), (Tier::Native, false));
    assert_eq!(page.url, at(&server, "/a"));
    assert!(page.retrieved_at >= before && page.retrieved_at <= chrono::Utc::now());
    let data = page.data();
    assert_eq!(data["outcome"], "ok");
    assert_eq!(data["tier"], "native");
    assert_eq!(data["title"], "Guide");
    assert!(data.get("text").is_none());
}

#[tokio::test]
async fn text_that_is_not_html_is_left_as_it_is() {
    let body = "# not <b>html</b>";
    let server = serve(
        "/a",
        ResponseTemplate::new(200).set_body_raw(body, "text/plain"),
    )
    .await;
    let page = page(&server, "/a", &Budget::PAGE).await;
    assert_eq!((page.text.as_str(), page.title), (body, None));
}

#[tokio::test]
async fn a_redirect_on_the_same_host_is_followed_and_both_addresses_kept() {
    let server = serve(
        "/old",
        ResponseTemplate::new(301).insert_header("location", "/new"),
    )
    .await;
    Mock::given(path("/new"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("moved", "text/plain"))
        .mount(&server)
        .await;
    let page = page(&server, "/old", &Budget::PAGE).await;
    assert_eq!(page.text, "moved");
    assert_eq!(
        (page.requested, page.url),
        (at(&server, "/old"), at(&server, "/new"))
    );
}

#[tokio::test]
async fn a_redirect_to_another_host_is_handed_back_without_going_there() {
    let server = MockServer::start().await;
    let port = server.address().port();
    let elsewhere = format!("http://localhost:{port}/other");
    Mock::given(path("/start"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", &*elsewhere))
        .mount(&server)
        .await;
    Mock::given(path("/other"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let start = Url::parse(&format!("http://127.0.0.1:{port}/start")).unwrap();
    let retrieved = retrieve(Preflight::allowing(|_| true), start.clone(), &Budget::PAGE).await;
    match retrieved.unwrap() {
        Retrieved::Elsewhere { status, from, to } => {
            assert_eq!((status, from, to.as_str()), (302, start, &*elsewhere));
        }
        other @ Retrieved::Page(_) => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_redirect_to_something_that_is_not_http_is_refused() {
    let away = ResponseTemplate::new(302).insert_header("location", "file:///etc/passwd");
    let server = serve("/a", away).await;
    let failure = retrieve(local(), at(&server, "/a"), &Budget::PAGE)
        .await
        .unwrap_err();
    assert_eq!(failure.ending(), Ending::Refused);
}

#[tokio::test]
async fn more_redirects_than_the_budget_allows_is_a_failure() {
    let server = serve(
        "/loop",
        ResponseTemplate::new(302).insert_header("location", "/loop"),
    )
    .await;
    let budget = Budget {
        max_redirects: 2,
        ..Budget::PAGE
    };
    let failure = retrieve(local(), at(&server, "/loop"), &budget)
        .await
        .unwrap_err();
    assert_eq!(failure, Failure::TooManyRedirects);
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn a_body_past_the_budget_is_cut_and_marked() {
    let body = "a".repeat(5_000);
    let server = serve(
        "/big",
        ResponseTemplate::new(200).set_body_raw(body, "text/plain"),
    )
    .await;
    let budget = Budget {
        max_bytes: 1_000,
        ..Budget::PAGE
    };
    let page = page(&server, "/big", &budget).await;
    assert_eq!((page.text.len(), page.truncated), (1_000, true));
}

#[tokio::test]
async fn a_binary_body_is_not_text() {
    let png =
        ResponseTemplate::new(200).set_body_raw(vec![0x89, b'P', b'N', b'G', 0, 0], "image/png");
    let server = serve("/logo", png).await;
    let failure = retrieve(local(), at(&server, "/logo"), &Budget::PAGE)
        .await
        .unwrap_err();
    assert_eq!(failure.ending(), Ending::NotText);
    assert!(failure.to_string().contains("image/png"), "{failure}");
}

#[tokio::test]
async fn an_error_status_still_returns_what_the_site_said() {
    let missing = ResponseTemplate::new(404).set_body_raw("no such page", "text/plain");
    let server = serve("/gone", missing).await;
    let page = page(&server, "/gone", &Budget::PAGE).await;
    assert_eq!(
        (page.status, page.ending(), page.text.as_str()),
        (404, Ending::HttpError, "no such page")
    );
}

#[tokio::test]
async fn an_inward_address_is_refused_before_any_request() {
    let server = serve("/a", ResponseTemplate::new(200)).await;
    let failure = retrieve(Preflight::default(), at(&server, "/a"), &Budget::PAGE)
        .await
        .unwrap_err();
    assert!(
        matches!(failure, Failure::Stopped(Stopped::Refused(_))),
        "{failure:?}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_closed_port_is_unreachable() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    drop(listener);
    let failure = retrieve(local(), closed, &Budget::PAGE).await.unwrap_err();
    assert_eq!(failure.ending(), Ending::Unreachable);
}

#[tokio::test]
async fn a_site_slower_than_the_budget_times_out() {
    let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(60));
    let server = serve("/slow", slow).await;
    let budget = Budget {
        time: Duration::from_millis(100),
        ..Budget::PAGE
    };
    let failure = retrieve(local(), at(&server, "/slow"), &budget)
        .await
        .unwrap_err();
    assert_eq!(failure, Failure::TimedOut(Duration::from_millis(100)));
}
