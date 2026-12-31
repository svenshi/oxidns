// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Manual downloads use the live configuration and share the executor's run
//! lock.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Request, StatusCode};
use serde::Deserialize;
use serde_json::json;

use super::DownloadRuntime;
use crate::api::{ApiHandler, ApiResponse, json_error, json_ok};
use crate::infra::error::Result;
use crate::register_plugin_api;

pub(super) fn register(runtime: Arc<DownloadRuntime>) -> Result<()> {
    register_plugin_api!(
        &runtime.tag,
        GET "/downloads" => DownloadListHandler(runtime.clone()),
        POST "/download" => DownloadRunHandler(runtime),
    )
}

#[derive(Debug)]
struct DownloadListHandler(Arc<DownloadRuntime>);

#[async_trait]
impl ApiHandler for DownloadListHandler {
    async fn handle(&self, _request: Request<Bytes>) -> ApiResponse {
        let downloads: Vec<_> = self
            .0
            .downloads
            .iter()
            .enumerate()
            .map(|(index, item)| json!({ "index": index, "url": item.url, "path": item.path }))
            .collect();
        json_ok(
            StatusCode::OK,
            &json!({
                "ok": true,
                "running": self.0.run_lock.try_lock().is_err(),
                "downloads": downloads,
            }),
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadRequest {
    /// A zero-based index in the live download list; omission downloads all
    /// items.
    index: Option<usize>,
}

#[derive(Debug)]
struct DownloadRunHandler(Arc<DownloadRuntime>);

#[async_trait]
impl ApiHandler for DownloadRunHandler {
    async fn handle(&self, request: Request<Bytes>) -> ApiResponse {
        let object = match serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(
            request.body(),
        ) {
            Ok(object) => object,
            Err(_) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "expected a JSON object",
                );
            }
        };
        let params =
            match serde_json::from_value::<DownloadRequest>(serde_json::Value::Object(object)) {
                Ok(params) => params,
                Err(_) => {
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "expected an object with an optional non-negative integer index",
                    );
                }
            };
        let downloads = match params.index {
            Some(index) => match self.0.downloads.get(index) {
                Some(item) => std::slice::from_ref(item),
                None => {
                    return json_error(
                        StatusCode::NOT_FOUND,
                        "download_not_found",
                        "download index is out of range",
                    );
                }
            },
            None => &self.0.downloads,
        };
        let Ok(_run) = self.0.run_lock.try_lock() else {
            return json_error(
                StatusCode::CONFLICT,
                "download_busy",
                "a download is already running",
            );
        };
        let (succeeded, failed) = self.0.download_batch(downloads).await;
        json_ok(
            StatusCode::OK,
            &json!({
                "ok": failed == 0,
                "total": downloads.len(),
                "succeeded": succeeded,
                "failed": failed,
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use http_body_util::BodyExt;
    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;
    use tokio::time::timeout;

    use super::*;
    use crate::infra::network::http_client::{HttpClient, HttpClientOptions};
    use crate::plugin::executor::download::{DownloadFactory, DownloadMetrics, DownloadTarget};
    use crate::plugin::test_utils::plugin_config;
    use crate::plugin::{PluginBuildSession, PluginFactory};

    fn executor(dir: &Path, urls: &[String]) -> Arc<DownloadRuntime> {
        Arc::new(DownloadRuntime {
            tag: "download_api_test".into(),
            client: HttpClient::new(HttpClientOptions::new(false, None)),
            timeout: Duration::from_secs(2),
            retries: 0,
            downloads: urls
                .iter()
                .enumerate()
                .map(|(index, url)| DownloadTarget {
                    url: url.clone(),
                    dir: dir.into(),
                    filename: format!("{index}.txt"),
                    path: dir.join(format!("{index}.txt")),
                })
                .collect(),
            insecure_skip_verify: false,
            socks5: None,
            metrics: Arc::new(DownloadMetrics::new("download_api_test".into())),
            run_lock: Mutex::new(()),
        })
    }

    async fn body(response: ApiResponse) -> Value {
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
    }

    async fn run(executor: &Arc<DownloadRuntime>, payload: &str) -> ApiResponse {
        timeout(
            Duration::from_secs(5),
            DownloadRunHandler(executor.clone()).handle(
                Request::builder()
                    .method("POST")
                    .body(Bytes::copy_from_slice(payload.as_bytes()))
                    .unwrap(),
            ),
        )
        .await
        .unwrap()
    }

    async fn mock_server(statuses: Vec<u16>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let reply = |status| {
            format!("HTTP/1.1 {status} Test\r\nContent-Length: 3\r\nConnection: close\r\n\r\nnew")
        };
        raw_server(
            statuses
                .into_iter()
                .map(|status| Some(reply(status)))
                .collect(),
        )
        .await
    }

    /// Answers each connection in turn with the bytes given, or not at all
    /// with none. Gives the paths asked for.
    async fn raw_server(
        replies: Vec<Option<String>>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            timeout(Duration::from_secs(30), async move {
                let (mut paths, mut unanswered) = (Vec::new(), Vec::new());
                for reply in replies {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(stream.read_u8().await.unwrap());
                    }
                    paths.push(
                        String::from_utf8(request)
                            .unwrap()
                            .split_whitespace()
                            .nth(1)
                            .unwrap()
                            .into(),
                    );
                    match reply {
                        Some(reply) => stream.write_all(reply.as_bytes()).await.unwrap(),
                        None => unanswered.push(stream),
                    }
                }
                paths
            })
            .await
            .unwrap()
        });
        (url, task)
    }

    #[tokio::test]
    async fn manual_download_selects_only_requested_item_and_updates_metrics() {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) = mock_server(vec![200]).await;
        let executor = executor(
            dir.path(),
            &[format!("{url}/first"), format!("{url}/second")],
        );
        std::fs::write(dir.path().join("1.txt"), "old").unwrap();
        let response = run(&executor, r#"{"index":1}"#).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            body(response).await,
            json!({"ok":true,"total":1,"succeeded":1,"failed":0})
        );
        assert_eq!(server.await.unwrap(), vec!["/second"]);
        assert!(!dir.path().join("0.txt").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("1.txt")).unwrap(),
            "new"
        );
        assert_eq!(executor.metrics.success_total.load(Ordering::Relaxed), 1);
        assert!(executor.run_lock.try_lock().is_ok());
    }

    #[tokio::test]
    async fn manual_download_all_continues_after_failure_and_preserves_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) = mock_server(vec![500, 200]).await;
        let executor = executor(
            dir.path(),
            &[format!("{url}/first"), format!("{url}/second")],
        );
        std::fs::write(dir.path().join("0.txt"), "old").unwrap();
        let response = run(&executor, "{}").await;
        assert_eq!(
            body(response).await,
            json!({"ok":false,"total":2,"succeeded":1,"failed":1})
        );
        assert_eq!(server.await.unwrap(), vec!["/first", "/second"]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("0.txt")).unwrap(),
            "old"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("1.txt")).unwrap(),
            "new"
        );
        assert_eq!(executor.metrics.failure_total.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn retries_recover_a_failed_item_and_count_one_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) = mock_server(vec![500, 200, 500, 500]).await;
        let mut executor = executor(
            dir.path(),
            &[format!("{url}/first"), format!("{url}/second")],
        );
        Arc::get_mut(&mut executor).unwrap().retries = 1;
        let response = run(&executor, "{}").await;
        assert_eq!(
            body(response).await,
            json!({"ok":false,"total":2,"succeeded":1,"failed":1})
        );
        assert_eq!(
            server.await.unwrap(),
            vec!["/first", "/first", "/second", "/second"]
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("0.txt")).unwrap(),
            "new"
        );
        assert!(!dir.path().join("1.txt").exists());
        assert_eq!(executor.metrics.success_total.load(Ordering::Relaxed), 1);
        assert_eq!(executor.metrics.failure_total.load(Ordering::Relaxed), 1);
        assert_eq!(executor.metrics.retry_total.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_failure_that_would_repeat_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) = mock_server(vec![404]).await;
        let mut executor = executor(dir.path(), &[format!("{url}/gone")]);
        Arc::get_mut(&mut executor).unwrap().retries = 2;
        let response = run(&executor, "{}").await;
        assert_eq!(body(response).await["failed"], 1);
        assert_eq!(server.await.unwrap(), vec!["/gone"]);
        assert_eq!(executor.metrics.failure_total.load(Ordering::Relaxed), 1);
        assert_eq!(executor.metrics.retry_total.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn a_retry_recovers_from_a_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let whole = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nnew";
        let (url, server) = raw_server(vec![None, Some(whole.into())]).await;
        let mut executor = executor(dir.path(), &[format!("{url}/slow")]);
        let runtime = Arc::get_mut(&mut executor).unwrap();
        (runtime.timeout, runtime.retries) = (Duration::from_secs(3), 1);
        let response = run(&executor, "{}").await;
        assert_eq!(body(response).await["succeeded"], 1);
        assert_eq!(server.await.unwrap(), vec!["/slow", "/slow"]);
        assert_eq!(executor.metrics.success_total.load(Ordering::Relaxed), 1);
        assert_eq!(executor.metrics.timeout_total.load(Ordering::Relaxed), 0);
        assert_eq!(executor.metrics.retry_total.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn attempts_that_break_off_keep_the_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("0.txt");
        std::fs::write(&target, "old").unwrap();
        let part = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnew";
        let (url, server) = raw_server(vec![Some(part.into()); 2]).await;
        let mut executor = executor(dir.path(), &[format!("{url}/file")]);
        Arc::get_mut(&mut executor).unwrap().retries = 1;
        let response = run(&executor, "{}").await;
        assert_eq!(body(response).await["failed"], 1);
        assert_eq!(server.await.unwrap(), vec!["/file", "/file"]);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(executor.metrics.failure_total.load(Ordering::Relaxed), 1);
        assert_eq!(executor.metrics.retry_total.load(Ordering::Relaxed), 1);
    }

    /// Runs what the plugin does before the server starts, with one retry.
    async fn start_up(dir: &Path, url: &str) -> crate::infra::error::Result<()> {
        let args = serde_yaml_ng::from_str(&format!(
            "retries: 1\ndownloads:\n  - url: '{url}/rules.txt'\n    dir: '{}'\n",
            dir.display()
        ))
        .unwrap();
        let config = plugin_config("download_startup_test", "download", Some(args));
        DownloadFactory
            .prepare_startup(&config, &PluginBuildSession::new())
            .await
    }

    #[tokio::test]
    async fn startup_retries_a_missing_file_until_the_retries_run_out() {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) = mock_server(vec![503, 200]).await;
        start_up(dir.path(), &url).await.unwrap();
        assert_eq!(server.await.unwrap(), vec!["/rules.txt", "/rules.txt"]);
        let target = dir.path().join("rules.txt");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        // Already there, it isn't asked for.
        start_up(dir.path(), "http://127.0.0.1:9").await.unwrap();

        std::fs::remove_file(&target).unwrap();
        let (url, server) = mock_server(vec![503, 503]).await;
        let err = start_up(dir.path(), &url).await.unwrap_err();
        assert!(err.to_string().contains("startup download failed"), "{err}");
        assert_eq!(server.await.unwrap(), vec!["/rules.txt", "/rules.txt"]);
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn manual_download_rejects_invalid_requests_and_overlapping_runs() {
        let dir = tempfile::tempdir().unwrap();
        let executor = executor(dir.path(), &["http://127.0.0.1:9/file".into()]);
        for payload in [
            "",
            "null",
            "[]",
            r#"{"index":-1}"#,
            r#"{"index":0.5}"#,
            r#"{"index":"0"}"#,
            r#"{"url":"http://example.com"}"#,
        ] {
            assert_eq!(
                run(&executor, payload).await.status(),
                StatusCode::BAD_REQUEST,
                "{payload}"
            );
        }
        assert_eq!(
            run(&executor, r#"{"index":1}"#).await.status(),
            StatusCode::NOT_FOUND
        );
        let guard = executor.run_lock.lock().await;
        assert_eq!(run(&executor, "{}").await.status(), StatusCode::CONFLICT);
        let response = DownloadListHandler(executor.clone())
            .handle(Request::new(Bytes::new()))
            .await;
        let list = body(response).await;
        assert_eq!(list["running"], true);
        assert_eq!(list["downloads"][0]["index"], 0);
        assert_eq!(list["downloads"][0]["url"], executor.downloads[0].url);
        drop(guard);
        assert_eq!(executor.metrics.failure_total.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn manual_download_timeout_is_reported_and_releases_lock() {
        let dir = tempfile::tempdir().unwrap();
        // A live listener with no response makes timeout deterministic.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut executor = executor(
            dir.path(),
            &[format!("http://{}/slow", listener.local_addr().unwrap())],
        );
        Arc::get_mut(&mut executor).unwrap().timeout = Duration::from_millis(20);
        let response = run(&executor, "{}").await;
        assert_eq!(
            body(response).await,
            json!({"ok":false,"total":1,"succeeded":0,"failed":1})
        );
        assert_eq!(executor.metrics.timeout_total.load(Ordering::Relaxed), 1);
        assert!(executor.run_lock.try_lock().is_ok());
    }
}
