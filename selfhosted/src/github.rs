//! GitHub user sign-in and repository admin proof.
use reqwest::Client;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::time::Duration;
use url::Url;

pub struct GitHubOAuth {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct GitHubUser {
    pub id: u64,
    pub login: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProvenRepo {
    pub repo_id: u64,
    pub full_name: String,
    pub installation_id: u64,
    pub private: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Http { path: String, status: u16 },
    Transport,
    Json,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http { path, status } => write!(f, "GitHub {path} → {status}"),
            Self::Transport => f.write_str("GitHub request failed"),
            Self::Json => f.write_str("GitHub response was not valid JSON"),
        }
    }
}
impl std::error::Error for Error {}

pub struct GitHub {
    client: Client,
    github: Url,
    api: Url,
}

impl Default for GitHub {
    fn default() -> Self {
        Self::new(
            Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(10))
                .build()
                .expect("GitHub HTTP client"),
            Url::parse("https://github.com").unwrap(),
            Url::parse("https://api.github.com").unwrap(),
        )
    }
}

impl GitHub {
    pub fn new(client: Client, github: Url, api: Url) -> Self {
        Self {
            client,
            github,
            api,
        }
    }

    pub fn authorize_url(&self, config: &GitHubOAuth, state: &str) -> String {
        let mut url = self.github.join("/login/oauth/authorize").unwrap();
        url.query_pairs_mut().extend_pairs([
            ("client_id", config.client_id.as_str()),
            ("redirect_uri", config.redirect_uri.as_str()),
            ("state", state),
        ]);
        url.into()
    }

    pub async fn exchange(
        &self,
        config: &GitHubOAuth,
        code: &str,
    ) -> Result<Option<String>, Error> {
        let res = self
            .client
            .post(self.github.join("/login/oauth/access_token").unwrap())
            .header("accept", "application/json")
            .json(
                &json!({"client_id": config.client_id, "client_secret": config.client_secret,
                "code": code, "redirect_uri": config.redirect_uri}),
            )
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        let data = res.json::<serde_json::Value>().await.unwrap_or_default();
        Ok(data
            .get("access_token")
            .and_then(|v| v.as_str())
            .map(str::to_owned))
    }

    pub async fn revoke(&self, config: &GitHubOAuth, token: &str) {
        let _ = self
            .client
            .delete(
                self.api
                    .join(&format!("/applications/{}/token", config.client_id))
                    .unwrap(),
            )
            .basic_auth(&config.client_id, Some(&config.client_secret))
            .header("accept", "application/vnd.github+json")
            .header("user-agent", "GitNotify")
            .json(&json!({"access_token": token}))
            .send()
            .await;
    }

    pub async fn github_user(&self, token: &str) -> Result<GitHubUser, Error> {
        self.gh(token, "/user").await
    }

    pub async fn proven_repos(&self, token: &str) -> Result<Vec<ProvenRepo>, Error> {
        #[derive(Deserialize)]
        struct Installation {
            id: u64,
        }
        #[derive(Deserialize)]
        struct Installations {
            installations: Vec<Installation>,
        }
        #[derive(Deserialize)]
        struct Permissions {
            admin: Option<bool>,
        }
        #[derive(Deserialize)]
        struct Repo {
            id: Option<u64>,
            full_name: Option<String>,
            private: Option<bool>,
            permissions: Option<Permissions>,
        }
        #[derive(Deserialize)]
        struct Repositories {
            repositories: Vec<Repo>,
        }
        let installations: Installations =
            self.gh(token, "/user/installations?per_page=100").await?;
        let mut out = Vec::new();
        for inst in installations.installations {
            for page in 1..=10 {
                let res: Repositories = self
                    .gh(
                        token,
                        &format!(
                            "/user/installations/{}/repositories?per_page=100&page={page}",
                            inst.id
                        ),
                    )
                    .await?;
                let count = res.repositories.len();
                for r in res.repositories {
                    if r.permissions.and_then(|p| p.admin) == Some(true) {
                        out.push(ProvenRepo {
                            repo_id: r.id.ok_or(Error::Json)?,
                            full_name: r.full_name.ok_or(Error::Json)?,
                            installation_id: inst.id,
                            private: r.private.ok_or(Error::Json)?,
                        });
                    }
                }
                if count < 100 {
                    break;
                }
            }
        }
        Ok(out)
    }

    async fn gh<T: DeserializeOwned>(&self, token: &str, path: &str) -> Result<T, Error> {
        let res = self
            .client
            .get(self.api.join(path).unwrap())
            .bearer_auth(token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "GitNotify")
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if !res.status().is_success() {
            return Err(Error::Http {
                path: path.into(),
                status: res.status().as_u16(),
            });
        }
        res.json().await.map_err(|_| Error::Json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, extract::Request, response::Response, routing::any};
    use std::sync::{Arc, Mutex};

    type Seen = Arc<
        Mutex<
            Vec<(
                String,
                String,
                reqwest::header::HeaderMap,
                serde_json::Value,
            )>,
        >,
    >;
    struct Mock {
        gh: GitHub,
        seen: Seen,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for Mock {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    async fn mock(handler: impl Fn(&str, usize) -> (u16, String) + Send + Sync + 'static) -> Mock {
        let seen: Seen = Arc::default();
        let captured = seen.clone();
        let handler = Arc::new(handler);
        let app = Router::new().fallback(any(move |req: Request| {
            let seen = captured.clone();
            let handler = handler.clone();
            async move {
                let (parts, body) = req.into_parts();
                let body: Bytes = axum::body::to_bytes(body, 10000).await.unwrap();
                let mut seen = seen.lock().unwrap();
                let path = parts.uri.to_string();
                seen.push((
                    parts.method.to_string(),
                    path.clone(),
                    parts.headers,
                    serde_json::from_slice(&body).unwrap_or_default(),
                ));
                let (status, body) = handler(&path, seen.len());
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body))
                    .unwrap()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Mock {
            gh: GitHub::new(
                Client::builder().no_proxy().build().unwrap(),
                url.clone(),
                url,
            ),
            seen,
            task,
        }
    }
    fn oauth() -> GitHubOAuth {
        GitHubOAuth {
            client_id: "test-client".into(),
            client_secret: "test-secret".into(),
            redirect_uri: "https://notify.test/oauth/github".into(),
        }
    }
    #[tokio::test]
    async fn stalled_response_returns_safe_transport_error() {
        let app = Router::new().fallback(any(|| async { std::future::pending::<String>().await }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let m = Mock {
            gh: GitHub {
                github: url.clone(),
                api: url,
                ..GitHub::default()
            },
            seen: Arc::default(),
            task,
        };
        let error = tokio::time::timeout(
            Duration::from_secs(15),
            m.gh.github_user("private-test-token"),
        )
        .await
        .expect("GitHub client must time out a stalled response")
        .unwrap_err();
        assert_eq!(error, Error::Transport);
        assert_eq!(error.to_string(), "GitHub request failed");
    }
    fn api_headers(headers: &reqwest::header::HeaderMap) {
        assert_eq!(headers["authorization"], "Bearer token");
        assert_eq!(headers["accept"], "application/vnd.github+json");
        assert_eq!(headers["x-github-api-version"], "2022-11-28");
        assert_eq!(headers["user-agent"], "GitNotify");
    }
    #[tokio::test]
    async fn caller_callback_and_state_for_sign_in_and_exchange() {
        let url = Url::parse(&GitHub::default().authorize_url(&oauth(), "browser-state")).unwrap();
        assert_eq!(
            url.origin().ascii_serialization() + url.path(),
            "https://github.com/login/oauth/authorize"
        );
        assert_eq!(
            url.query_pairs().into_owned().collect::<Vec<_>>(),
            vec![
                ("client_id".into(), "test-client".into()),
                ("redirect_uri".into(), oauth().redirect_uri),
                ("state".into(), "browser-state".into())
            ]
        );
        let m = mock(|_, _| (200, json!({"access_token":"token"}).to_string())).await;
        assert_eq!(
            m.gh.exchange(&oauth(), "code").await.unwrap(),
            Some("token".into())
        );
        let seen = m.seen.lock().unwrap();
        let r = &seen[0];
        assert_eq!((&*r.0, &*r.1), ("POST", "/login/oauth/access_token"));
        assert_eq!(r.2["accept"], "application/json");
        assert_eq!(r.2["content-type"], "application/json");
        assert_eq!(
            r.3,
            json!({"client_id":"test-client","client_secret":"test-secret","redirect_uri":oauth().redirect_uri,"code":"code"})
        );
    }
    #[tokio::test]
    async fn only_user_for_identity_and_failed_response() {
        let m = mock(|_, n| {
            if n == 1 {
                (200, json!({"id":17,"login":"reader"}).to_string())
            } else {
                (403, String::new())
            }
        })
        .await;
        assert_eq!(
            m.gh.github_user("token").await.unwrap(),
            GitHubUser {
                id: 17,
                login: "reader".into()
            }
        );
        assert_eq!(
            m.gh.github_user("token").await.unwrap_err().to_string(),
            "GitHub /user → 403"
        );
        let seen = m.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        for r in seen.iter() {
            assert_eq!((&*r.0, &*r.1), ("GET", "/user"));
            api_headers(&r.2);
        }
    }
    #[tokio::test]
    async fn admin_proof_across_pages_and_installations() {
        let m = mock(|path, _| {
            let repo = json!({"id":1,"full_name":"o/admin","private":true,"permissions":{"admin":true}});
            let body = if path == "/user/installations?per_page=100" { json!({"installations":[{"id":11},{"id":12}]}) }
            else if path == "/user/installations/12/repositories?per_page=100&page=1" { json!({"repositories":[{"id":3,"full_name":"o/other","private":true,"permissions":{"admin":true}}]}) }
            else if path == "/user/installations/11/repositories?per_page=100&page=1" {
                let mut repos = vec![repo.clone()];
                for _ in 0..99 { let mut r = repo.clone(); r["permissions"]["admin"] = json!(false); repos.push(r); }
                json!({"repositories":repos})
            } else { assert_eq!(path, "/user/installations/11/repositories?per_page=100&page=2"); json!({"repositories":[{"id":2,"full_name":"o/page-two","private":true,"permissions":{"admin":true}},{"id":4,"full_name":"o/no-permissions"}]}) };
            (200, body.to_string())
        }).await;
        assert_eq!(
            serde_json::to_value(m.gh.proven_repos("token").await.unwrap()).unwrap(),
            json!([
            {"repoId":1,"fullName":"o/admin","installationId":11,"private":true},
            {"repoId":2,"fullName":"o/page-two","installationId":11,"private":true},
            {"repoId":3,"fullName":"o/other","installationId":12,"private":true}])
        );
        let seen = m.seen.lock().unwrap();
        assert_eq!(seen.len(), 4);
        for r in seen.iter() {
            api_headers(&r.2);
        }
    }
    #[tokio::test]
    async fn ten_page_limit_per_installation() {
        let m = mock(|path, n| {
            (
                200,
                if n == 1 {
                    json!({"installations":[{"id":11}]})
                } else {
                    assert_eq!(
                        path,
                        format!(
                            "/user/installations/11/repositories?per_page=100&page={}",
                            n - 1
                        )
                    );
                    json!({"repositories":vec![json!({"permissions":{}});100]})
                }
                .to_string(),
            )
        })
        .await;
        assert!(m.gh.proven_repos("token").await.unwrap().is_empty());
        assert_eq!(m.seen.lock().unwrap().len(), 11);
    }
    #[tokio::test]
    async fn rejected_or_malformed_exchange_and_best_effort_revoke() {
        let m = mock(|_, n| match n {
            1 => (200, json!({"error":"bad_code"}).to_string()),
            2 => (200, "not-json".into()),
            _ => (204, String::new()),
        })
        .await;
        for _ in 0..2 {
            assert_eq!(m.gh.exchange(&oauth(), "bad").await.unwrap(), None);
        }
        m.gh.revoke(&oauth(), "token").await;
        {
            let seen = m.seen.lock().unwrap();
            let r = &seen[2];
            assert_eq!(
                (&*r.0, &*r.1),
                ("DELETE", "/applications/test-client/token")
            );
            assert_eq!(
                r.2["authorization"],
                "Basic dGVzdC1jbGllbnQ6dGVzdC1zZWNyZXQ="
            );
            assert_eq!(r.2["accept"], "application/vnd.github+json");
            assert_eq!(r.2["user-agent"], "GitNotify");
            assert_eq!(r.2["content-type"], "application/json");
            assert!(!r.2.contains_key("x-github-api-version"));
            assert_eq!(r.3, json!({"access_token":"token"}));
        }
        m.task.abort();
        // A closed listener gives a deterministic transport failure.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        drop(listener);
        let offline = GitHub::new(
            Client::builder().no_proxy().build().unwrap(),
            url.clone(),
            url,
        );
        offline.revoke(&oauth(), "token").await;
        assert_eq!(
            offline.exchange(&oauth(), "code").await,
            Err(Error::Transport)
        );
        assert_eq!(offline.github_user("token").await, Err(Error::Transport));
    }
    #[tokio::test]
    async fn additional_http_and_json_error_paths() {
        let m = mock(|_, _| (500, json!({"access_token":"token"}).to_string())).await;
        assert_eq!(
            m.gh.exchange(&oauth(), "code").await.unwrap(),
            Some("token".into())
        );
        m.gh.revoke(&oauth(), "token").await;
        assert_eq!(
            m.gh.proven_repos("token").await.unwrap_err(),
            Error::Http {
                path: "/user/installations?per_page=100".into(),
                status: 500
            }
        );
        let m = mock(|_, n| {
            if n == 1 {
                (200, json!({"installations":[{"id":11}]}).to_string())
            } else {
                (403, String::new())
            }
        })
        .await;
        assert_eq!(
            m.gh.proven_repos("token").await.unwrap_err(),
            Error::Http {
                path: "/user/installations/11/repositories?per_page=100&page=1".into(),
                status: 403
            }
        );
        let m = mock(|_, _| (200, "not-json".into())).await;
        assert_eq!(m.gh.github_user("token").await, Err(Error::Json));
        assert_eq!(m.gh.proven_repos("token").await, Err(Error::Json));
    }
}
