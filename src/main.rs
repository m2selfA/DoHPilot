#![cfg_attr(windows, windows_subsystem = "windows")]

mod gui;

use doh_pilot::config::AppConfig;
use doh_pilot::service::DohService;
use gui::Reachability;
use gui::{GuiCallbacks, GuiState};
use std::sync::{Arc, RwLock};
use tokio::runtime::Runtime;
use tokio::sync::Mutex;

const UPSTREAM_TEST_TIMEOUT_SECS: u64 = 15;

fn main() {
    let config = AppConfig::load_or_default().unwrap_or_default();
    let endpoint = format!(
        "https://{}:{}/dns-query",
        config.local_bind_address, config.port
    );
    let initial = GuiState {
        local_endpoint: endpoint,
        target_domains: config.target_domains.join(", "),
        periodic_retest: config.auto_select,
        retest_interval_secs: config.retest_interval_secs,
        upstreams: config
            .upstreams
            .iter()
            .map(|s| gui::UpstreamServer::new(&s.name, &s.url))
            .collect(),
        ..GuiState::default()
    };
    let state = Arc::new(RwLock::new(initial));
    let config_shared = Arc::new(RwLock::new(config));
    let runtime = Arc::new(Runtime::new().expect("Tokio runtime initialization failed"));
    let service = Arc::new(Mutex::new(DohService::new()));
    let mut callbacks = GuiCallbacks::default();
    {
        let runtime = runtime.clone();
        let config = config_shared.clone();
        callbacks.test_all = Some(Arc::new(move |gui_state| {
            if let Ok(mut state) = gui_state.write() {
                for server in &mut state.upstreams {
                    if server.enabled {
                        server.status = Reachability::Testing;
                    }
                }
                state.last_error = None;
                state.last_action = Some("Testing upstreams...".into());
            }
            let runtime = runtime.clone();
            let config = config.clone();
            let task_runtime = runtime.clone();
            runtime.spawn(async move {
                let client = match reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(10))
                    .build()
                {
                    Ok(c) => c,
                    Err(e) => {
                        if let Ok(mut s) = gui_state.write() {
                            s.last_error = Some(e.to_string());
                            s.last_action = Some("Upstream tests failed".into());
                        }
                        return;
                    }
                };
                let (mut targets, servers) = gui_state
                    .read()
                    .map(|s| (s.target_domain_list(), s.upstreams.clone()))
                    .unwrap_or_default();
                if targets.is_empty() {
                    targets.push("linux.do".into());
                }
                let mut tasks = Vec::new();
                for (index, server) in servers.into_iter().enumerate() {
                    if server.enabled {
                        let client = client.clone();
                        let targets = targets.clone();
                        tasks.push(task_runtime.spawn(async move {
                            let timeout_domain = targets
                                .first()
                                .cloned()
                                .unwrap_or_else(|| "linux.do".into());
                            let result = match tokio::time::timeout(
                                std::time::Duration::from_secs(UPSTREAM_TEST_TIMEOUT_SECS),
                                async {
                                    let mut result =
                                        doh_pilot::config::ReachabilityResult::failure(
                                            timeout_domain.clone(),
                                            "all target domains failed",
                                        );
                                    for domain in &targets {
                                        let current = doh_pilot::service::test_upstream(
                                            &client,
                                            &server.endpoint,
                                            domain,
                                        )
                                        .await;
                                        result = current.clone();
                                        if current.reachable {
                                            break;
                                        }
                                    }
                                    result
                                },
                            )
                            .await
                            {
                                Ok(result) => result,
                                Err(_) => doh_pilot::config::ReachabilityResult::failure(
                                    timeout_domain,
                                    format!(
                                        "upstream test timed out after {UPSTREAM_TEST_TIMEOUT_SECS}s"
                                    ),
                                ),
                            };
                            (index, result)
                        }));
                    }
                }
                for task in tasks {
                    if let Ok((index, result)) = task.await
                        && let Ok(mut s) = gui_state.write()
                    {
                        s.upstreams[index].status = if result.reachable {
                            Reachability::Reachable {
                                latency_ms: result.latency_ms.unwrap_or(0),
                                detail: result.tested_domain,
                            }
                        } else {
                            Reachability::Unreachable {
                                error: result.error.unwrap_or_else(|| "test failed".into()),
                            }
                        };
                    }
                }
                if let Ok(c) = config.write() {
                    c.save().ok();
                }
                if let Ok(mut s) = gui_state.write() {
                    s.last_action = Some("Upstream tests completed".into());
                }
            });
        }));
    }
    {
        let config = config_shared.clone();
        callbacks.auto_select = Some(Arc::new(move |gui_state| {
            if let Ok(mut s) = gui_state.write() {
                let candidate = s
                    .upstreams
                    .iter()
                    .enumerate()
                    .filter_map(|(i, u)| match u.status {
                        Reachability::Reachable { latency_ms, .. } => Some((i, latency_ms)),
                        _ => None,
                    })
                    .min_by_key(|(_, l)| *l)
                    .map(|(i, _)| i);
                s.selected_upstream = candidate;
                s.last_action = Some(
                    candidate
                        .map(|i| format!("Selected {}", s.upstreams[i].name))
                        .unwrap_or_else(|| "No reachable upstream is available".into()),
                );
                if let Ok(mut c) = config.write() {
                    c.selected_upstream_id =
                        candidate.and_then(|i| c.upstreams.get(i).map(|u| u.id.clone()));
                    c.save().ok();
                }
            }
        }));
    }
    {
        let config = config_shared.clone();
        callbacks.force_select = Some(Arc::new(move |gui_state, index| {
            if let Ok(mut s) = gui_state.write()
                && index < s.upstreams.len()
            {
                s.selected_upstream = Some(index);
                s.last_action = Some(format!("Forced upstream: {}", s.upstreams[index].name));
                if let Ok(mut c) = config.write() {
                    c.selected_upstream_id = c.upstreams.get(index).map(|u| u.id.clone());
                    c.save().ok();
                }
            }
        }));
    }
    {
        let config = config_shared.clone();
        let service = service.clone();
        let runtime = runtime.clone();
        callbacks.service = Some(Arc::new(move |gui_state, running| {
            let config = config.clone();
            let service = service.clone();
            if running {
                let cert_dir = AppConfig::config_dir().unwrap_or_else(|_| std::env::temp_dir());
                let cert = cert_dir.join("localhost.crt");
                let key = cert_dir.join("localhost.key");
                runtime.spawn(async move {
                    let result = service
                        .lock()
                        .await
                        .start_tls(config, cert, key)
                        .await
                        .map_err(|e| e.to_string());
                    if let Err(error) = result
                        && let Ok(mut state) = gui_state.write()
                    {
                        state.service_running = false;
                        state.last_error = Some(error);
                    }
                });
            } else {
                let service = service.clone();
                runtime.spawn(async move {
                    service.lock().await.stop();
                });
            }
        }));
    }
    {
        callbacks.set_edge_doh = Some(Arc::new(move |gui_state| {
            let endpoint = gui_state
                .read()
                .map(|s| s.local_endpoint.clone())
                .unwrap_or_default();
            match doh_pilot::edge::set_edge_doh(&endpoint, None) {
                Ok(_) => {
                    if let Ok(mut s) = gui_state.write() {
                        s.last_action = Some("Edge DoH updated".into());
                    }
                }
                Err(e) => {
                    if let Ok(mut s) = gui_state.write() {
                        s.last_error = Some(e.to_string());
                    }
                }
            }
        }));
    }
    if let Some(test_action) = callbacks.test_all.clone() {
        let monitor_state = state.clone();
        let monitor_runtime = runtime.clone();
        monitor_runtime.spawn(async move {
            loop {
                let interval = monitor_state
                    .read()
                    .map(|s| s.retest_interval_secs.max(15))
                    .unwrap_or(300);
                tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
                let should_test = monitor_state
                    .read()
                    .map(|s| s.service_running && s.periodic_retest)
                    .unwrap_or(false);
                if should_test {
                    test_action(monitor_state.clone());
                }
            }
        });
    }
    if config_shared
        .read()
        .map(|c| c.start_on_boot)
        .unwrap_or(false)
        && let Some(action) = callbacks.service.clone()
    {
        action(state.clone(), true);
    }
    gui::run(state, callbacks);
}
