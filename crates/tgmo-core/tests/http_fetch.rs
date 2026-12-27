use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use tgmo_core::{
    config::FetchConfig,
    http::{FetchError, HttpFetcher, PageFetcher},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};
use url::Url;

#[derive(Clone)]
struct Route {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Route {
    fn new(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.to_owned(),
        }
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

struct TestServer {
    base_url: String,
    hits: Arc<Mutex<HashMap<String, usize>>>,
    task: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn spawn_server(routes: HashMap<&str, Route>) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let routes: Arc<HashMap<String, Route>> = Arc::new(
        routes
            .into_iter()
            .map(|(path, route)| (path.to_owned(), route))
            .collect(),
    );
    let hits = Arc::new(Mutex::new(HashMap::new()));
    let hits_for_task = hits.clone();

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _peer)) = listener.accept().await else {
                break;
            };
            let routes = routes.clone();
            let hits = hits_for_task.clone();
            tokio::spawn(async move {
                let mut collected = Vec::new();
                let mut buffer = [0u8; 2048];
                loop {
                    let Ok(read) = stream.read(&mut buffer).await else {
                        return;
                    };
                    if read == 0 {
                        break;
                    }
                    collected.extend_from_slice(&buffer[..read]);
                    if collected.windows(4).any(|window| window == b"\r\n\r\n")
                        || collected.len() > 64 * 1024
                    {
                        break;
                    }
                }

                let request = String::from_utf8_lossy(&collected);
                let target = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let path = target.split('?').next().unwrap_or(target).to_owned();
                *hits.lock().unwrap().entry(path.clone()).or_insert(0) += 1;

                let route = routes.get(&path).cloned().unwrap_or_else(|| Route {
                    status: 404,
                    headers: Vec::new(),
                    body: "not found".to_owned(),
                });
                let reason = match route.status {
                    200 => "OK",
                    302 => "Found",
                    403 => "Forbidden",
                    404 => "Not Found",
                    429 => "Too Many Requests",
                    _ => "Status",
                };
                let mut response = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    route.status,
                    reason,
                    route.body.len()
                );
                for (name, value) in &route.headers {
                    response.push_str(&format!("{name}: {value}\r\n"));
                }
                response.push_str("\r\n");
                response.push_str(&route.body);
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    TestServer {
        base_url: format!("http://{address}"),
        hits,
        task,
    }
}

fn fetch_config() -> FetchConfig {
    FetchConfig {
        timeout_seconds: 5,
        domain_interval_ms: 0,
        allow_private_hosts: true,
        respect_robots: false,
        ..FetchConfig::default()
    }
}

#[tokio::test]
async fn fetches_html_and_follows_valid_redirects() {
    let server = spawn_server(HashMap::from([
        ("/start", Route::new(302, "").header("Location", "/final")),
        ("/final", Route::new(200, "<html>final page</html>")),
    ]))
    .await;
    let fetcher = HttpFetcher::new(fetch_config()).unwrap();
    let url = Url::parse(&format!("{}/start", server.base_url)).unwrap();
    let page = fetcher.fetch(&url).await.unwrap();
    assert_eq!(page.status, 200);
    assert_eq!(page.body, "<html>final page</html>");
    assert_eq!(page.final_url.path(), "/final");
    let hits = server.hits.lock().unwrap();
    assert_eq!(hits.get("/start"), Some(&1));
    assert_eq!(hits.get("/final"), Some(&1));
}

#[tokio::test]
async fn robots_disallow_prevents_page_request_and_is_cached() {
    let server = spawn_server(HashMap::from([
        (
            "/robots.txt",
            Route::new(200, "User-agent: *\nDisallow: /private\n"),
        ),
        ("/private/page", Route::new(200, "should never be fetched")),
        ("/public/page", Route::new(200, "public page")),
    ]))
    .await;
    let mut config = fetch_config();
    config.respect_robots = true;
    let fetcher = HttpFetcher::new(config).unwrap();

    let private_url = Url::parse(&format!("{}/private/page", server.base_url)).unwrap();
    let error = fetcher.fetch(&private_url).await.unwrap_err();
    assert!(matches!(error, FetchError::RobotsDisallowed { .. }));

    let public_url = Url::parse(&format!("{}/public/page", server.base_url)).unwrap();
    let page = fetcher.fetch(&public_url).await.unwrap();
    assert_eq!(page.body, "public page");

    let hits = server.hits.lock().unwrap();
    assert_eq!(hits.get("/robots.txt"), Some(&1));
    assert_eq!(hits.get("/private/page"), None);
    assert_eq!(hits.get("/public/page"), Some(&1));
}

#[tokio::test]
async fn challenge_pages_and_rate_limits_are_explicit_failures() {
    let challenge = include_str!("../fixtures/cloudflare_challenge.html");
    let server = spawn_server(HashMap::from([
        ("/challenge", Route::new(403, challenge)),
        (
            "/limited",
            Route::new(429, "slow down").header("Retry-After", "7"),
        ),
    ]))
    .await;
    let fetcher = HttpFetcher::new(fetch_config()).unwrap();

    let challenge_url = Url::parse(&format!("{}/challenge", server.base_url)).unwrap();
    let error = fetcher.fetch(&challenge_url).await.unwrap_err();
    assert!(matches!(
        error,
        FetchError::AccessBlocked {
            status: 403,
            challenge: true
        }
    ));
    assert!(error.is_access_blocked());

    let limited_url = Url::parse(&format!("{}/limited", server.base_url)).unwrap();
    let error = fetcher.fetch(&limited_url).await.unwrap_err();
    assert!(matches!(
        error,
        FetchError::RateLimited {
            retry_after_seconds: Some(7)
        }
    ));
}

#[tokio::test]
async fn requests_to_the_same_domain_are_paced() {
    let server = spawn_server(HashMap::from([
        ("/one", Route::new(200, "one")),
        ("/two", Route::new(200, "two")),
    ]))
    .await;
    let mut config = fetch_config();
    config.domain_interval_ms = 100;
    let fetcher = HttpFetcher::new(config).unwrap();

    let one = Url::parse(&format!("{}/one", server.base_url)).unwrap();
    let two = Url::parse(&format!("{}/two", server.base_url)).unwrap();
    let first = fetcher.fetch(&one).await.unwrap();
    let started = Instant::now();
    let second = fetcher.fetch(&two).await.unwrap();
    let elapsed = started.elapsed();

    assert_eq!(first.body, "one");
    assert_eq!(second.body, "two");
    assert!(
        elapsed.as_millis() >= 70,
        "second request was not paced: {elapsed:?}"
    );
}
