pub use aclp_hooks::cloud::{
    Bearer, CloudProfile, DEFAULT_CLOUD_URL, LEARNING_NEEDS_CLOUD, LEARNING_OFF, LEARNING_OFF_FIX,
    LEGACY_CLOUD_URL, SESSION_ENDED, active, canonical_cloud_url, cloud_config_path,
    is_cloud_target, is_loopback_host, is_personal_cloud_origin, learning, learning_off,
    learning_settings_url, load, origin_of, remove, same_cloud_origin, same_origin, save,
    set_active,
};
use superaligned_engine::core::compat::Env;

use crate::harness::settings::read_settings;

pub const DESKTOP_TOKEN_PREFIX: &str = "sa_desktop_";

#[must_use]
pub fn is_desktop_token(token: &str) -> bool {
    token.trim().starts_with(DESKTOP_TOKEN_PREFIX)
}

#[must_use]
pub fn bearer_for_url(home: &str, env: &Env, url: &str) -> Bearer {
    match read_settings(env).token {
        Some(key) => Bearer::Key(key),
        None => Bearer::for_url(home, url),
    }
}

#[must_use]
pub fn is_cloud_url(home: &str, url: &str) -> bool {
    is_personal_cloud_origin(url)
        || active(home).is_some_and(|p| {
            let has_account = p.client_id.is_some() || p.user_email.is_some();
            has_account && same_cloud_origin(&p.url, url)
        })
}

#[must_use]
pub fn stored_key(home: &str, url: &str) -> Option<String> {
    load(home)
        .filter(|p| p.client_id.is_none() && same_cloud_origin(&p.url, url))
        .map(|p| p.token)
}

#[must_use]
pub fn send_failure(base: &str, err: &str) -> String {
    if err == SESSION_ENDED {
        return err.to_owned();
    }
    format!("{base}: {err}; is Superaligned running there?")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use aclp_hooks::cloud::now_secs;

    use super::*;
    use crate::commands::test_cloud::{FakeCloud, bearer, sign_in, token_requests};
    use crate::commands::test_http::serve;
    use crate::http::client;

    const ENDED: u64 = 1;

    fn signed_in(tag: &str, url: &str, refresh: &str, expires_at: u64) -> String {
        let home = temp_home(tag);
        sign_in(&home, url, refresh, expires_at);
        home
    }

    fn stored(home: &str) -> CloudProfile {
        load(home).unwrap_or_else(|| panic!("cloud.json is gone"))
    }

    fn temp_home(tag: &str) -> String {
        let dir = std::env::temp_dir().join(format!(
            "sa-cloud-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn save_load_and_remove_cloud_profile_with_private_mode() {
        let home = temp_home("rw");
        assert!(load(&home).is_none());

        let profile = CloudProfile {
            url: "https://platform.superaligned.to/".to_owned(),
            token: "sa_pat_secret_123".to_owned(),
            user_email: Some("alice@example.com".to_owned()),
            user_name: Some("Alice".to_owned()),
            graph: Some("default".to_owned()),
            active: true,
            ..CloudProfile::default()
        };
        let path = save(&home, &profile).unwrap_or_else(|e| panic!("{e}"));
        assert!(path.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = load(&home).unwrap_or_else(|| panic!("expected cloud profile"));
        assert_eq!(loaded.url, "https://platform.superaligned.to");
        assert_eq!(loaded.token, "sa_pat_secret_123");
        assert_eq!(loaded.user_email.as_deref(), Some("alice@example.com"));

        let env = Env::new();
        assert_eq!(
            bearer_for_url(&home, &env, "https://platform.superaligned.to")
                .stored()
                .as_deref(),
            Some("sa_pat_secret_123")
        );
        assert_eq!(
            bearer_for_url(&home, &env, "https://app.superaligned.to")
                .stored()
                .as_deref(),
            Some("sa_pat_secret_123")
        );
        assert_eq!(
            bearer_for_url(&home, &env, "http://127.0.0.1:8787").stored(),
            None
        );

        let mut env_override = Env::new();
        env_override.insert("SUPERALIGNED_TOKEN".to_owned(), "env_tok".to_owned());
        assert_eq!(
            bearer_for_url(&home, &env_override, "http://127.0.0.1:8787")
                .stored()
                .as_deref(),
            Some("env_tok")
        );

        assert_eq!(remove(&home).ok(), Some(true));
        assert!(load(&home).is_none());
        assert_eq!(remove(&home).ok(), Some(false));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn active_defaults_true_and_false_hides_profile_from_active_only() {
        let home = temp_home("active");
        let path = cloud_config_path(&home);
        std::fs::create_dir_all(path.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &path,
            r#"{"url":"https://platform.superaligned.to","token":"tok"}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(load(&home).is_some_and(|p| p.active));
        assert!(active(&home).is_some());

        let mut profile = load(&home).unwrap_or_else(|| panic!("profile"));
        profile.active = false;
        save(&home, &profile).unwrap_or_else(|e| panic!("{e}"));
        assert!(load(&home).is_some_and(|p| !p.active));
        assert!(active(&home).is_none());
        assert_eq!(
            bearer_for_url(&home, &Env::new(), "https://platform.superaligned.to")
                .stored()
                .as_deref(),
            Some("tok")
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn legacy_app_cloud_json_matches_platform_origin_and_canonicalizes_on_write() {
        let home = temp_home("legacy-app");
        let path = cloud_config_path(&home);
        std::fs::create_dir_all(path.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &path,
            r#"{"url":"https://app.superaligned.to","token":"sa_pat_legacy","user_email":"alice@example.com"}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let env = Env::new();
        assert_eq!(DEFAULT_CLOUD_URL, "https://platform.superaligned.to");
        assert!(is_cloud_url(&home, "https://platform.superaligned.to"));
        assert!(is_cloud_url(&home, "https://app.superaligned.to"));
        assert!(!is_cloud_url(&home, "http://app.superaligned.to"));
        assert!(!is_cloud_url(&home, "https://staging.superaligned.to"));
        assert_eq!(
            bearer_for_url(&home, &env, "https://platform.superaligned.to")
                .stored()
                .as_deref(),
            Some("sa_pat_legacy")
        );
        assert_eq!(
            bearer_for_url(&home, &env, "https://app.superaligned.to")
                .stored()
                .as_deref(),
            Some("sa_pat_legacy")
        );
        assert_eq!(
            stored_key(&home, "https://platform.superaligned.to").as_deref(),
            Some("sa_pat_legacy")
        );
        assert_eq!(
            bearer_for_url(&home, &env, "https://staging.superaligned.to").stored(),
            None
        );

        let switched = set_active(&home, true)
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("expected profile"));
        assert_eq!(switched.url, "https://platform.superaligned.to");
        assert_eq!(
            load(&home).map(|p| p.url).as_deref(),
            Some("https://platform.superaligned.to")
        );
        assert_eq!(
            bearer_for_url(&home, &env, "https://app.superaligned.to")
                .stored()
                .as_deref(),
            Some("sa_pat_legacy")
        );

        let legacy_profile = CloudProfile {
            url: "https://app.superaligned.to/".to_owned(),
            token: "sa_pat_saved".to_owned(),
            active: true,
            ..CloudProfile::default()
        };
        save(&home, &legacy_profile).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            load(&home).map(|p| p.url).as_deref(),
            Some("https://platform.superaligned.to")
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn an_expired_token_is_refreshed_and_the_rotated_pair_is_stored() {
        let (_, stub) = FakeCloud::start().await;
        let home = signed_in("refresh", &stub.url, "refresh-0", ENDED);

        let token = Bearer::for_url(&home, &stub.url).token(None).await;
        assert_eq!(token, Ok(Some("access-1".to_owned())));
        let cur = stored(&home);
        assert_eq!(cur.token, "access-1");
        assert_eq!(cur.refresh_token.as_deref(), Some("refresh-1"));
        assert!(cur.expires_at.is_some_and(|at| at > now_secs() + 3000));
        assert_eq!(token_requests(&stub).len(), 1);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn a_401_causes_one_refresh_and_one_retry() {
        let (cloud, stub) = FakeCloud::start().await;
        let home = signed_in("retry", &stub.url, "refresh-0", now_secs() + 3000);
        cloud.accept_only("another-token");
        let http = client().unwrap_or_else(|e| panic!("{e}"));
        let bearer = Bearer::for_url(&home, &stub.url);
        let health = || http.get(format!("{}/v1/health", stub.url));

        let res = bearer
            .send(health())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(res.status().is_success(), "{}", res.status());
        assert_eq!(token_requests(&stub).len(), 1);

        let fixed = Bearer::Key("another-token".to_owned());
        let res = fixed.send(health()).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(res.status().as_u16(), 401);
        assert_eq!(token_requests(&stub).len(), 1);
        let calls = |r: &&String| r.starts_with("GET /v1/health ");
        assert_eq!(stub.requests().iter().filter(calls).count(), 3);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn a_request_to_another_origin_gets_no_cloud_token_and_no_refresh() {
        let (_, stub) = FakeCloud::start().await;
        let other = serve(|_| (401, "{}".to_owned())).await;
        let http = client().unwrap_or_else(|e| panic!("{e}"));

        for expires_at in [now_secs() + 3000, ENDED] {
            let home = signed_in("foreign", &stub.url, "refresh-0", expires_at);
            let res = Bearer::for_url(&home, &stub.url)
                .send(http.get(format!("{}/v1/health", other.url)))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(res.status().as_u16(), 401);
            let _ = std::fs::remove_dir_all(&home);
        }
        let sent: Vec<String> = other.requests().iter().map(|r| bearer(r)).collect();
        assert_eq!(sent, ["", ""]);
        assert!(token_requests(&stub).is_empty());
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_the_pair_and_an_ended_session_asks_for_a_login() {
        let (cloud, stub) = FakeCloud::start().await;
        cloud.down.store(true, Ordering::SeqCst);

        let home = signed_in("down", &stub.url, "refresh-0", ENDED);
        let before = stored(&home);
        let bearer = Bearer::for_url(&home, &stub.url);
        let failed = bearer.token(None).await;
        assert!(failed.is_err_and(|e| e.contains("could not refresh")));
        assert!(stored(&home) == before);

        let soon = signed_in("soon", &stub.url, "refresh-0", now_secs() + 60);
        let still = Bearer::for_url(&soon, &stub.url).token(None).await;
        assert_eq!(still, Ok(Some("access-0".to_owned())));

        cloud.down.store(false, Ordering::SeqCst);
        let ended = signed_in("ended", &stub.url, "refresh-used", ENDED);
        let bearer = Bearer::for_url(&ended, &stub.url);
        let sent = token_requests(&stub).len();
        for _ in 0..2 {
            let failed = bearer.token(None).await;
            assert_eq!(failed, Err(SESSION_ENDED.to_owned()));
        }
        assert_eq!(token_requests(&stub).len(), sent + 1);
        assert_eq!(stored(&ended).refresh_token, None);
        assert!(!send_failure(&stub.url, SESSION_ENDED).contains("serve"));

        for dir in [home, soon, ended] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn a_redirected_token_request_leaks_nothing_and_keeps_the_pair() {
        let elsewhere = serve(|_| {
            let pair = r#"{"access_token":"other","refresh_token":"other","expires_in":3600}"#;
            (200, pair.to_owned())
        })
        .await;
        let (cloud, stub) = FakeCloud::start().await;
        if let Ok(mut url) = cloud.moved_to.lock() {
            *url = Some(format!("{}/oauth/token", elsewhere.url));
        }
        let home = signed_in("moved", &stub.url, "refresh-0", ENDED);
        let before = stored(&home);

        let failed = Bearer::for_url(&home, &stub.url).token(None).await;
        assert!(failed.is_err_and(|e| e.contains("HTTP 307")));
        assert_eq!(token_requests(&stub).len(), 1);
        assert!(elsewhere.requests().is_empty());
        assert!(stored(&home) == before);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_mode_change_during_a_refresh_keeps_the_new_pair() {
        let (_, stub) = FakeCloud::start().await;
        let home = signed_in("mode", &stub.url, "refresh-0", ENDED);
        let bearer = Bearer::for_url(&home, &stub.url);
        let refresh = tokio::spawn(async move { bearer.token(None).await });
        while stub.requests().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        set_active(&home, false).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            refresh
                .await
                .is_ok_and(|r| r == Ok(Some("access-1".to_owned())))
        );

        let cur = stored(&home);
        assert!(!cur.active);
        assert_eq!(cur.token, "access-1");
        assert_eq!(cur.refresh_token.as_deref(), Some("refresh-1"));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn is_desktop_token_detects_desktop_prefix_only() {
        assert!(is_desktop_token("sa_desktop_abc123"));
        assert!(is_desktop_token("  sa_desktop_xyz  "));
        assert!(!is_desktop_token("sa_pat_abc123"));
        assert!(!is_desktop_token("sa_admin_abc123"));
        assert!(!is_desktop_token(""));
    }
}
