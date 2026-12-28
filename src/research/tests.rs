use std::net::IpAddr;
use std::time::Duration;

use reqwest::Url;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::markdown::from_html;
use super::preflight::{Preflight, Stopped};
use super::{Budget, Ending, Failure, Hit, Page, Retrieved, SearxNg, Tier, retrieve};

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

async fn searx(reply: ResponseTemplate) -> (MockServer, SearxNg) {
    let server = serve("/search", reply).await;
    let provider = SearxNg::at(&server.uri()).unwrap();
    (server, provider)
}

fn results(found: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({"query": "q", "results": found}))
}

#[tokio::test]
async fn hits_come_back_ranked_with_title_address_and_snippet() {
    let found = serde_json::json!([
        {"url": "https://a.example/one", "title": "One", "content": "first\n  snippet", "engine": "x"},
        {"url": "https://b.example/two", "title": "Two"},
    ]);
    let (_server, provider) = searx(results(found)).await;
    let before = chrono::Utc::now();
    let hits = provider.search("q", 8, &Budget::SEARCH).await.unwrap();
    let first = Hit {
        rank: 1,
        title: "One".into(),
        url: Url::parse("https://a.example/one").unwrap(),
        snippet: "first snippet".into(),
    };
    assert_eq!(hits.list[0], first);
    assert_eq!((hits.list[1].rank, hits.list[1].snippet.as_str()), (2, ""));
    assert_eq!((hits.list.len(), hits.dropped), (2, 0));
    assert!(hits.retrieved_at >= before);
}

#[tokio::test]
async fn the_query_is_sent_whole_and_asks_for_json() {
    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .and(wiremock::matchers::query_param("q", "rust & \"go\" ?x=1"))
        .and(wiremock::matchers::query_param("format", "json"))
        .respond_with(results(
            serde_json::json!([{"url": "https://a.example/", "title": "t"}]),
        ))
        .mount(&server)
        .await;
    let provider = SearxNg::at(&server.uri()).unwrap();
    let hits = provider
        .search("rust & \"go\" ?x=1", 8, &Budget::SEARCH)
        .await
        .unwrap();
    assert_eq!(hits.list.len(), 1);
}

#[tokio::test]
async fn an_instance_under_a_path_is_asked_under_that_path() {
    let reply = results(serde_json::json!([{"url": "https://a.example/", "title": "t"}]));
    let server = serve("/searx/search", reply).await;
    for address in [
        format!("{}/searx", server.uri()),
        format!("{}/searx/", server.uri()),
    ] {
        let provider = SearxNg::at(&address).unwrap();
        let hits = provider.search("q", 8, &Budget::SEARCH).await.unwrap();
        assert_eq!(hits.list.len(), 1, "{address}");
    }
}

#[tokio::test]
async fn no_more_hits_than_asked_for() {
    let many: Vec<_> = (0..30)
        .map(|n| serde_json::json!({"url": format!("https://a.example/{n}"), "title": "t"}))
        .collect();
    let (_server, provider) = searx(results(many.into())).await;
    let hits = provider.search("q", 3, &Budget::SEARCH).await.unwrap();
    let ranks: Vec<usize> = hits.list.iter().map(|hit| hit.rank).collect();
    assert_eq!(ranks, [1, 2, 3]);
}

#[tokio::test]
async fn a_hit_without_a_plain_http_address_is_dropped_and_counted() {
    let found = serde_json::json!([
        {"url": "javascript:alert(1)", "title": "a"},
        {"url": "file:///etc/passwd", "title": "b"},
        {"url": "http://user:pw@c.example/", "title": "c"},
        {"title": "no address"},
        {"url": "https://ok.example/", "title": "ok"},
    ]);
    let (_server, provider) = searx(results(found)).await;
    let hits = provider.search("q", 8, &Budget::SEARCH).await.unwrap();
    assert_eq!((hits.list.len(), hits.dropped), (1, 4));
    assert_eq!((hits.list[0].rank, hits.list[0].title.as_str()), (1, "ok"));
}

#[tokio::test]
async fn nothing_found_is_no_hits_and_not_a_failure() {
    let (_server, provider) = searx(results(serde_json::json!([]))).await;
    let hits = provider.search("q", 8, &Budget::SEARCH).await.unwrap();
    assert!(hits.list.is_empty() && hits.dropped == 0);
}

#[tokio::test]
async fn a_reply_that_is_not_the_documented_json_is_unreadable() {
    let html = ResponseTemplate::new(200).set_body_raw("<html>search</html>", "text/html");
    let other = ResponseTemplate::new(200).set_body_json(serde_json::json!({"error": "x"}));
    for reply in [html, other] {
        let (_server, provider) = searx(reply).await;
        let failure = provider.search("q", 8, &Budget::SEARCH).await.unwrap_err();
        assert_eq!(failure.ending(), Ending::Unreadable, "{failure}");
        assert!(failure.to_string().contains("SearXNG"), "{failure}");
    }
}

#[tokio::test]
async fn a_403_says_how_to_turn_json_on() {
    let (_server, provider) = searx(ResponseTemplate::new(403)).await;
    let failure = provider.search("q", 8, &Budget::SEARCH).await.unwrap_err();
    assert_eq!(failure.ending(), Ending::HttpError);
    let said = failure.to_string();
    assert!(
        said.contains("403") && said.contains("formats") && said.contains("json"),
        "{said}"
    );
    let (_server, provider) = searx(ResponseTemplate::new(500)).await;
    let failure = provider.search("q", 8, &Budget::SEARCH).await.unwrap_err();
    assert!(!failure.to_string().contains("formats"), "{failure}");
}

#[tokio::test]
async fn a_redirect_from_the_endpoint_is_refused_and_not_followed() {
    let away = ResponseTemplate::new(302).insert_header("location", "/elsewhere");
    let (server, provider) = searx(away).await;
    Mock::given(path("/elsewhere"))
        .respond_with(results(serde_json::json!([])))
        .expect(0)
        .mount(&server)
        .await;
    let failure = provider.search("q", 8, &Budget::SEARCH).await.unwrap_err();
    assert_eq!(failure.ending(), Ending::Refused);
    assert!(
        failure.to_string().contains("research.searxng"),
        "{failure}"
    );
}

#[tokio::test]
async fn an_endpoint_on_a_link_local_address_is_never_contacted() {
    let provider = SearxNg::at("http://169.254.169.254/latest").unwrap();
    let failure = provider.search("q", 8, &Budget::SEARCH).await.unwrap_err();
    assert_eq!(failure.ending(), Ending::Refused);
}

#[tokio::test]
async fn a_slow_endpoint_times_out() {
    let slow = results(serde_json::json!([])).set_delay(Duration::from_secs(60));
    let (_server, provider) = searx(slow).await;
    let budget = Budget {
        time: Duration::from_millis(100),
        ..Budget::SEARCH
    };
    let failure = provider.search("q", 8, &budget).await.unwrap_err();
    assert_eq!(failure.ending(), Ending::TimedOut);
}

#[tokio::test]
async fn a_reply_past_the_budget_is_unreadable_and_not_half_a_list() {
    let found = serde_json::json!([{"url": "https://a.example/", "title": "t".repeat(5_000)}]);
    let (_server, provider) = searx(results(found)).await;
    let budget = Budget {
        max_bytes: 1_000,
        ..Budget::SEARCH
    };
    let failure = provider.search("q", 8, &budget).await.unwrap_err();
    assert_eq!(failure.ending(), Ending::Unreadable);
}

#[test]
fn only_a_plain_http_address_is_an_endpoint() {
    for bad in [
        "localhost:8080",
        "ftp://searx.example",
        "http://user:pw@searx.example",
        "",
        "search",
    ] {
        assert!(SearxNg::at(bad).is_err(), "{bad}");
    }
    let provider = SearxNg::at("http://localhost:8080").unwrap();
    assert_eq!(provider.endpoint().as_str(), "http://localhost:8080/");
}
