//! WindUI management surface for DoHPilot.
use std::sync::{Arc, RwLock};
use std::time::Duration;
use windui::prelude::*;

const UPSTREAM_ROW_END_GUTTER: i32 = 16;

pub type SharedGuiState = Arc<RwLock<GuiState>>;
pub type StateAction = Arc<dyn Fn(SharedGuiState) + Send + Sync>;
pub type ServiceAction = Arc<dyn Fn(SharedGuiState, bool) + Send + Sync>;
pub type ServerAction = Arc<dyn Fn(SharedGuiState, usize) + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Reachability {
    #[default]
    Unknown,
    Testing,
    Reachable {
        latency_ms: u64,
        detail: String,
    },
    Unreachable {
        error: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamServer {
    pub name: String,
    pub endpoint: String,
    pub enabled: bool,
    pub status: Reachability,
}

impl UpstreamServer {
    pub fn new(name: impl Into<String>, endpoint: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            endpoint: endpoint.into(),
            enabled: true,
            status: Reachability::Unknown,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GuiState {
    pub service_running: bool,
    pub local_endpoint: String,
    pub upstreams: Vec<UpstreamServer>,
    pub selected_upstream: Option<usize>,
    pub target_domains: String,
    pub periodic_retest: bool,
    pub retest_interval_secs: u64,
    pub last_action: Option<String>,
    pub last_error: Option<String>,
}

impl Default for GuiState {
    fn default() -> Self {
        Self {
            service_running: false,
            local_endpoint: "https://127.0.0.1:5053/dns-query".into(),
            upstreams: vec![
                UpstreamServer::new("Cloudflare", "https://cloudflare-dns.com/dns-query"),
                UpstreamServer::new("Google", "https://dns.google/dns-query"),
            ],
            selected_upstream: None,
            target_domains: "linux.do".into(),
            periodic_retest: true,
            retest_interval_secs: 300,
            last_action: None,
            last_error: None,
        }
    }
}

impl GuiState {
    pub fn target_domain_list(&self) -> Vec<String> {
        self.target_domains
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

#[derive(Clone, Default)]
pub struct GuiCallbacks {
    pub test_all: Option<StateAction>,
    pub auto_select: Option<StateAction>,
    pub service: Option<ServiceAction>,
    pub force_select: Option<ServerAction>,
    pub set_edge_doh: Option<StateAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Unknown,
    Testing,
    Reachable,
    Unreachable,
}

fn status_text(state: &GuiState) -> String {
    let selected = state
        .selected_upstream
        .and_then(|i| state.upstreams.get(i))
        .map(|s| s.name.as_str())
        .unwrap_or("None");
    format!(
        "Service: {} | Upstream: {} | {}",
        if state.service_running {
            "running"
        } else {
            "stopped"
        },
        selected,
        state.local_endpoint
    )
}

fn selected_info(state: &GuiState) -> (String, String) {
    state
        .selected_upstream
        .and_then(|i| state.upstreams.get(i))
        .map(|server| (server.name.clone(), server.endpoint.clone()))
        .unwrap_or_else(|| {
            (
                "No upstream selected".into(),
                "Run Auto select or choose Use".into(),
            )
        })
}

fn status_kind(status: &Reachability) -> StatusKind {
    match status {
        Reachability::Unknown => StatusKind::Unknown,
        Reachability::Testing => StatusKind::Testing,
        Reachability::Reachable { .. } => StatusKind::Reachable,
        Reachability::Unreachable { .. } => StatusKind::Unreachable,
    }
}

fn reachability_label(status: &Reachability) -> String {
    match status {
        Reachability::Unknown => "Not tested".into(),
        Reachability::Testing => "Testing".into(),
        Reachability::Reachable { .. } => "Reachable".into(),
        Reachability::Unreachable { .. } => "Unreachable".into(),
    }
}

fn reachability_detail(status: &Reachability) -> String {
    match status {
        Reachability::Unknown | Reachability::Testing => String::new(),
        Reachability::Reachable { detail, .. } => detail.clone(),
        Reachability::Unreachable { error } => error.clone(),
    }
}

fn latency_text(status: &Reachability) -> String {
    match status {
        Reachability::Reachable { latency_ms, .. } => format!("{latency_ms} ms"),
        Reachability::Testing => "...".into(),
        Reachability::Unknown | Reachability::Unreachable { .. } => "-".into(),
    }
}

fn status_chip(label: Signal<String>, kind: Signal<StatusKind>) -> Element {
    fn variant(
        label: Signal<String>,
        kind: Signal<StatusKind>,
        expected: StatusKind,
        role: Role,
    ) -> Element {
        Element::row()
            .cross(Align::Center)
            .padding_xy(8, 3)
            .corner(999.0)
            .bg_role_alpha(role, 0.15)
            .child(
                Element::label_signal(label)
                    .font_size(11.5)
                    .font_weight(600)
                    .fg_role(role)
                    .max_lines(1)
                    .truncate(Truncate::End),
            )
            .visible_when(move || kind.get() == expected)
    }

    Element::stack()
        .width_match()
        .child(variant(label, kind, StatusKind::Unknown, Role::TextMuted))
        .child(variant(label, kind, StatusKind::Testing, Role::Warning))
        .child(variant(label, kind, StatusKind::Reachable, Role::Success))
        .child(variant(label, kind, StatusKind::Unreachable, Role::Danger))
}

fn service_chip(running: Signal<bool>) -> Element {
    Element::stack()
        .child(
            Element::badge_intent("Running", Intent::Success).visible_when(move || running.get()),
        )
        .child(
            Element::badge_intent("Stopped", Intent::Neutral).visible_when(move || !running.get()),
        )
}

fn stat_card(label: &str, value: Signal<String>, detail: Signal<String>) -> Element {
    Element::col()
        .width_match()
        .height(84)
        .padding_xy(14, 10)
        .spacing(4)
        .bg_role(Role::Surface)
        .corner(10.0)
        .border_role(Role::Border, 1)
        .child(
            Element::label(label)
                .font_size(11.0)
                .font_weight(600)
                .fg_role(Role::TextMuted),
        )
        .child(
            Element::label_signal(value)
                .font_size(16.0)
                .font_weight(650)
                .fg_role(Role::Text)
                .max_lines(1)
                .truncate(Truncate::End),
        )
        .child(
            Element::label_signal(detail)
                .font_size(10.5)
                .fg_role(Role::TextSubtle)
                .max_lines(1)
                .truncate(Truncate::End),
        )
}

fn service_button(
    state: SharedGuiState,
    action: Option<ServiceAction>,
    running: Signal<bool>,
    status: Signal<String>,
    action_text: Signal<String>,
    start: bool,
) -> Element {
    let state_for_click = state.clone();
    let action_for_click = action;
    Element::button(if start {
        "Start service"
    } else {
        "Stop service"
    })
    .small()
    .intent(if start {
        Intent::Success
    } else {
        Intent::Danger
    })
    .visible_when(move || running.get() != start)
    .on_click(move |_| {
        if let Ok(mut state) = state_for_click.write() {
            state.service_running = start;
            state.last_action = Some(if start {
                "Starting service".into()
            } else {
                "Stopping service".into()
            });
            status.set(status_text(&state));
            action_text.set(state.last_action.clone().unwrap_or_default());
        }
        if let Some(action) = &action_for_click {
            action(state_for_click.clone(), start);
        }
    })
}

fn retest_choice(interval_secs: u64) -> usize {
    match interval_secs {
        0..=30 => 0,
        31..=60 => 1,
        61..=300 => 2,
        _ => 3,
    }
}

fn retest_interval(choice: usize) -> u64 {
    match choice {
        0 => 30,
        1 => 60,
        2 => 300,
        _ => 900,
    }
}

pub fn run(state: SharedGuiState, callbacks: GuiCallbacks) {
    let snapshot = state.read().map(|s| s.clone()).unwrap_or_default();
    let status = signal(status_text(&snapshot));
    let action_text = signal(
        snapshot
            .last_action
            .clone()
            .unwrap_or_else(|| "Ready".into()),
    );
    let running = signal(snapshot.service_running);
    let target_domains = signal(snapshot.target_domains.clone());
    let periodic_retest = signal(snapshot.periodic_retest);
    let retest_period = signal(retest_choice(snapshot.retest_interval_secs));

    let service_value = signal(if snapshot.service_running {
        "Running".into()
    } else {
        "Stopped".into()
    });
    let service_detail = signal(if snapshot.service_running {
        "Forwarding DNS queries".into()
    } else {
        "Local listener is idle".into()
    });
    let endpoint_value = signal(snapshot.local_endpoint.clone());
    let endpoint_detail = signal("RFC 8484 over local HTTPS".into());
    let (selected_name, selected_endpoint) = selected_info(&snapshot);
    let selected_value = signal(selected_name);
    let selected_detail = signal(selected_endpoint);
    let reachable_value = signal(format!(
        "{} / {}",
        snapshot
            .upstreams
            .iter()
            .filter(|server| matches!(server.status, Reachability::Reachable { .. }))
            .count(),
        snapshot.upstreams.len()
    ));
    let reachable_detail = signal("Ready upstreams".into());

    let row_statuses: Vec<Signal<String>> = snapshot
        .upstreams
        .iter()
        .map(|server| signal(reachability_label(&server.status)))
        .collect();
    let row_status_kinds: Vec<Signal<StatusKind>> = snapshot
        .upstreams
        .iter()
        .map(|server| signal(status_kind(&server.status)))
        .collect();
    let row_latencies: Vec<Signal<String>> = snapshot
        .upstreams
        .iter()
        .map(|server| signal(latency_text(&server.status)))
        .collect();
    let row_details: Vec<Signal<String>> = snapshot
        .upstreams
        .iter()
        .map(|server| signal(reachability_detail(&server.status)))
        .collect();
    let row_selected: Vec<Signal<bool>> = snapshot
        .upstreams
        .iter()
        .enumerate()
        .map(|(index, _)| signal(snapshot.selected_upstream == Some(index)))
        .collect();

    let upstream_rows: Vec<Vec<Element>> = snapshot
        .upstreams
        .iter()
        .enumerate()
        .map(|(index, server)| {
            let selected = row_selected[index];
            let row_state = state.clone();
            let row_action = callbacks.force_select.clone();
            let current_badge = Element::badge_intent("Current", Intent::Success)
                .visible_when(move || selected.get());
            let use_button = Element::button("Use")
                .small()
                .outline()
                .neutral()
                .visible_when(move || !selected.get())
                .on_click(move |_| {
                    if let Some(action) = &row_action {
                        action(row_state.clone(), index);
                    }
                });
            let server_cell = Element::col()
                .width_match()
                .spacing(3)
                .padding_xy(12, 7)
                .child(
                    Element::row()
                        .cross(Align::Center)
                        .spacing(7)
                        .child(
                            Element::label(server.name.clone())
                                .font_size(13.0)
                                .font_weight(600)
                                .fg_role(Role::Text)
                                .max_lines(1)
                                .truncate(Truncate::End)
                                .weight(1.0),
                        )
                        .child(current_badge),
                )
                .child(
                    Element::label(server.endpoint.clone())
                        .font_size(11.0)
                        .fg_role(Role::TextMuted)
                        .max_lines(1)
                        .truncate(Truncate::End),
                );
            let status_cell = status_chip(row_statuses[index], row_status_kinds[index]);
            let latency_cell = Element::col()
                .width_match()
                .padding_xy(10, 7)
                .spacing(2)
                .child(
                    Element::label_signal(row_latencies[index])
                        .font_size(12.0)
                        .font_weight(600)
                        .fg_role(Role::Text)
                        .max_lines(1)
                        .truncate(Truncate::End),
                )
                .child(
                    Element::label_signal(row_details[index])
                        .font_size(10.0)
                        .fg_role(Role::TextSubtle)
                        .max_lines(1)
                        .truncate(Truncate::End),
                );
            let action_cell = Element::row()
                .width_match()
                .cross(Align::Center)
                .spacing(6)
                .padding_xy(8, 7)
                .child(use_button)
                .child(
                    Element::badge_intent("Current", Intent::Success)
                        .visible_when(move || selected.get()),
                )
                .child(Element::leaf().width(UPSTREAM_ROW_END_GUTTER).height(1));
            vec![server_cell, status_cell, latency_cell, action_cell]
        })
        .collect();

    let upstream_table = Element::table_custom(
        vec![
            ("Upstream server".into(), 2.7),
            ("Reachability".into(), 1.25),
            ("Latency".into(), 0.95),
            ("Action".into(), 0.95),
        ],
        upstream_rows,
    )
    .height(350);
    let upstream_panel = Element::card(
        "Upstream servers",
        Element::col()
            .width_match()
            .spacing(8)
            .child(
                Element::label(format!(
                    "{} configured | results update after Test all",
                    snapshot.upstreams.len()
                ))
                .font_size(11.5)
                .fg_role(Role::TextMuted),
            )
            .child(upstream_table),
    )
    .border_role(Role::Border, 1)
    .weight(1.0);

    let target_input = Element::text_input(target_domains, "linux.do")
        .leading_icon('>')
        .width_match();
    let target_card = Element::card(
        "Test targets",
        Element::col()
            .width_match()
            .spacing(8)
            .child(
                Element::label("Domains to resolve through each upstream")
                    .font_size(11.5)
                    .fg_role(Role::TextMuted),
            )
            .child(target_input)
            .child(
                Element::label("Use commas or spaces for multiple targets")
                    .font_size(10.5)
                    .fg_role(Role::TextSubtle),
            ),
    )
    .border_role(Role::Border, 1);

    let periodic_card = Element::card(
        "Background checks",
        Element::col()
            .width_match()
            .spacing(10)
            .child(
                Element::row()
                    .width_match()
                    .cross(Align::Center)
                    .spacing(8)
                    .child(
                        Element::col()
                            .weight(1.0)
                            .spacing(2)
                            .child(
                                Element::label("Automatic re-test")
                                    .font_size(12.5)
                                    .font_weight(600)
                                    .fg_role(Role::Text),
                            )
                            .child(
                                Element::label("Re-test while the local service is running")
                                    .font_size(10.5)
                                    .fg_role(Role::TextSubtle),
                            ),
                    )
                    .child(Element::switch(periodic_retest).small()),
            )
            .child(
                Element::row()
                    .width_match()
                    .cross(Align::Center)
                    .spacing(8)
                    .child(
                        Element::label("Interval")
                            .font_size(12.0)
                            .fg_role(Role::TextMuted)
                            .weight(1.0),
                    )
                    .child(
                        Element::dropdown(
                            vec![
                                "Every 30 seconds",
                                "Every minute",
                                "Every 5 minutes",
                                "Every 15 minutes",
                            ],
                            retest_period,
                        )
                        .width(150),
                    ),
            ),
    )
    .border_role(Role::Border, 1);

    let edge_state = state.clone();
    let edge_action = callbacks.set_edge_doh.clone();
    let edge_card = Element::card(
        "Edge integration",
        Element::col()
            .width_match()
            .spacing(8)
            .child(
                Element::label("Apply the local endpoint to the active Edge profile")
                    .font_size(11.5)
                    .fg_role(Role::TextMuted),
            )
            .child(
                Element::label(snapshot.local_endpoint.clone())
                    .font_size(11.0)
                    .fg_role(Role::Text)
                    .max_lines(2)
                    .truncate(Truncate::End),
            )
            .child(
                Element::button("Set Edge DoH")
                    .small()
                    .outline()
                    .on_click(move |_| {
                        if let Some(action) = &edge_action {
                            action(edge_state.clone());
                        }
                    }),
            ),
    )
    .border_role(Role::Border, 1);

    let state_for_start = state.clone();
    let state_for_stop = state.clone();
    let service_action_for_start = callbacks.service.clone();
    let service_action_for_stop = callbacks.service.clone();
    let start_button = service_button(
        state_for_start,
        service_action_for_start,
        running,
        status,
        action_text,
        true,
    );
    let stop_button = service_button(
        state_for_stop,
        service_action_for_stop,
        running,
        status,
        action_text,
        false,
    );

    let test_state = state.clone();
    let test_action = callbacks.test_all.clone();
    let test_button = Element::button("Test all").small().on_click(move |_| {
        action_text.set("Testing upstreams...".into());
        if let Some(action) = &test_action {
            action(test_state.clone());
        }
    });
    let auto_state = state.clone();
    let auto_action = callbacks.auto_select.clone();
    let auto_button = Element::button("Auto select")
        .small()
        .outline()
        .neutral()
        .on_click(move |_| {
            if let Some(action) = &auto_action {
                action(auto_state.clone());
            }
        });

    let action_bar = Element::row()
        .width_match()
        .cross(Align::Center)
        .spacing(8)
        .padding_xy(12, 10)
        .bg_role(Role::Surface)
        .corner(10.0)
        .border_role(Role::Border, 1)
        .child(
            Element::label("Quick actions")
                .font_size(12.0)
                .font_weight(600)
                .fg_role(Role::TextMuted),
        )
        .child(start_button)
        .child(stop_button)
        .child(test_button)
        .child(auto_button)
        .child(
            Element::label_signal(action_text)
                .weight(1.0)
                .font_size(11.0)
                .fg_role(Role::TextMuted)
                .max_lines(1)
                .truncate(Truncate::End),
        );

    let header = Element::row()
        .width_match()
        .cross(Align::Center)
        .spacing(12)
        .child(
            Element::col()
                .weight(1.0)
                .spacing(3)
                .child(
                    Element::label("DoHPilot")
                        .font_size(25.0)
                        .font_weight(700)
                        .fg_role(Role::Text),
                )
                .child(
                    Element::label("Local DoH routing control center")
                        .font_size(12.0)
                        .fg_role(Role::TextMuted),
                ),
        )
        .child(service_chip(running));

    let overview = Element::grid(
        4,
        10,
        vec![
            stat_card("Service", service_value, service_detail),
            stat_card("Local endpoint", endpoint_value, endpoint_detail),
            stat_card("Current upstream", selected_value, selected_detail),
            stat_card("Reachable", reachable_value, reachable_detail),
        ],
    );

    let settings = Element::col()
        .width(310)
        .spacing(12)
        .child(target_card)
        .child(periodic_card)
        .child(edge_card);
    let main_content = Element::row()
        .width_match()
        .cross(Align::Start)
        .spacing(14)
        .child(upstream_panel)
        .child(settings);

    let footer = Element::row()
        .width_match()
        .cross(Align::Center)
        .spacing(8)
        .padding_xy(12, 9)
        .bg_role(Role::SurfaceAlt)
        .corner(8.0)
        .child(
            Element::label("Recent action")
                .font_size(11.0)
                .font_weight(600)
                .fg_role(Role::TextMuted),
        )
        .child(
            Element::label_signal(action_text)
                .weight(1.0)
                .font_size(11.0)
                .fg_role(Role::Text)
                .max_lines(1)
                .truncate(Truncate::End),
        );

    let ui = Element::scroll().fill().child(
        Element::col()
            .width_match()
            .padding(22)
            .spacing(14)
            .bg_role(Role::Bg)
            .child(header)
            .child(overview)
            .child(action_bar)
            .child(main_content)
            .child(footer),
    );

    let tray_state = state.clone();
    let tray_service = callbacks.service.clone();
    let tray_select = callbacks.force_select.clone();
    let tray_start_state = tray_state.clone();
    let tray_select_state = tray_state.clone();
    let tray = Tray::new()
        .tooltip("DoHPilot")
        .icon_rgba(16, 16, include_bytes!("../assets/dohpilot-icon-16.rgba"))
        .on_left_click(|ctx| ctx.show_window())
        .menu(vec![
            TrayMenuItem::item("Show window", |ctx| ctx.show_window()),
            TrayMenuItem::item("Start / Stop Service", move |_| {
                let running = tray_start_state
                    .read()
                    .map(|s| s.service_running)
                    .unwrap_or(false);
                if let Some(action) = &tray_service {
                    action(tray_start_state.clone(), !running);
                }
            }),
            TrayMenuItem::item("Quick Switch: Best Reachable", move |_| {
                let index = tray_select_state.read().ok().and_then(|s| {
                    s.upstreams
                        .iter()
                        .enumerate()
                        .find(|(_, u)| matches!(u.status, Reachability::Reachable { .. }))
                        .map(|(i, _)| i)
                });
                if let (Some(action), Some(index)) = (&tray_select, index) {
                    action(tray_select_state.clone(), index);
                }
            }),
            TrayMenuItem::separator(),
            TrayMenuItem::item("Exit", |ctx| ctx.quit()),
        ]);

    let state_for_poll = state.clone();
    let action_for_poll = action_text;
    let status_for_poll = status;
    let running_for_poll = running;
    let target_for_poll = target_domains;
    let periodic_for_poll = periodic_retest;
    let retest_period_for_poll = retest_period;
    let service_value_for_poll = service_value;
    let service_detail_for_poll = service_detail;
    let endpoint_value_for_poll = endpoint_value;
    let selected_value_for_poll = selected_value;
    let selected_detail_for_poll = selected_detail;
    let reachable_value_for_poll = reachable_value;
    let row_statuses_for_poll = row_statuses;
    let row_status_kinds_for_poll = row_status_kinds;
    let row_latencies_for_poll = row_latencies;
    let row_details_for_poll = row_details;
    let row_selected_for_poll = row_selected;
    App::new("DoHPilot", 1080, 720)
        .tray(tray)
        .content(ui)
        .on_interval(Duration::from_millis(200), move |_| {
            // Bound inputs stay UI-responsive while the shared state remains the source used by the service monitor.
            let edited_targets = target_for_poll.get();
            let edited_periodic = periodic_for_poll.get();
            let edited_interval = retest_interval(retest_period_for_poll.get());
            if let Ok(mut state) = state_for_poll.write() {
                if state.target_domains != edited_targets {
                    state.target_domains = edited_targets;
                    state.last_action = Some("Target domains updated".into());
                }
                if state.periodic_retest != edited_periodic {
                    state.periodic_retest = edited_periodic;
                    state.last_action = Some(if edited_periodic {
                        "Automatic re-test enabled".into()
                    } else {
                        "Automatic re-test disabled".into()
                    });
                }
                if state.retest_interval_secs != edited_interval {
                    state.retest_interval_secs = edited_interval;
                    state.last_action = Some(format!("Re-test interval: {edited_interval}s"));
                }
            }

            let snapshot = state_for_poll
                .read()
                .map(|state| state.clone())
                .unwrap_or_default();
            let next_action = snapshot
                .last_error
                .clone()
                .or_else(|| snapshot.last_action.clone())
                .unwrap_or_else(|| "Ready".into());
            if action_for_poll.try_get().as_deref() != Some(next_action.as_str()) {
                action_for_poll.set(next_action);
            }
            let next_status = status_text(&snapshot);
            if status_for_poll.try_get().as_deref() != Some(next_status.as_str()) {
                status_for_poll.set(next_status);
            }
            if running_for_poll.get() != snapshot.service_running {
                running_for_poll.set(snapshot.service_running);
            }
            let service_label = if snapshot.service_running {
                "Running"
            } else {
                "Stopped"
            };
            if service_value_for_poll.try_get().as_deref() != Some(service_label) {
                service_value_for_poll.set(service_label.into());
            }
            let service_detail = if snapshot.service_running {
                "Forwarding DNS queries"
            } else {
                "Local listener is idle"
            };
            if service_detail_for_poll.try_get().as_deref() != Some(service_detail) {
                service_detail_for_poll.set(service_detail.into());
            }
            if endpoint_value_for_poll.try_get().as_deref()
                != Some(snapshot.local_endpoint.as_str())
            {
                endpoint_value_for_poll.set(snapshot.local_endpoint.clone());
            }
            let (next_name, next_endpoint) = selected_info(&snapshot);
            if selected_value_for_poll.try_get().as_deref() != Some(next_name.as_str()) {
                selected_value_for_poll.set(next_name);
            }
            if selected_detail_for_poll.try_get().as_deref() != Some(next_endpoint.as_str()) {
                selected_detail_for_poll.set(next_endpoint);
            }
            let reachable = snapshot
                .upstreams
                .iter()
                .filter(|server| matches!(server.status, Reachability::Reachable { .. }))
                .count();
            let reachable_label = format!("{} / {}", reachable, snapshot.upstreams.len());
            if reachable_value_for_poll.try_get().as_deref() != Some(reachable_label.as_str()) {
                reachable_value_for_poll.set(reachable_label);
            }
            for (index, server) in snapshot.upstreams.iter().enumerate() {
                if let Some(signal) = row_statuses_for_poll.get(index) {
                    let next = reachability_label(&server.status);
                    if signal.try_get().as_deref() != Some(next.as_str()) {
                        signal.set(next);
                    }
                }
                if let Some(signal) = row_status_kinds_for_poll.get(index) {
                    let next = status_kind(&server.status);
                    if signal.get() != next {
                        signal.set(next);
                    }
                }
                if let Some(signal) = row_latencies_for_poll.get(index) {
                    let next = latency_text(&server.status);
                    if signal.try_get().as_deref() != Some(next.as_str()) {
                        signal.set(next);
                    }
                }
                if let Some(signal) = row_details_for_poll.get(index) {
                    let next = reachability_detail(&server.status);
                    if signal.try_get().as_deref() != Some(next.as_str()) {
                        signal.set(next);
                    }
                }
                if let Some(signal) = row_selected_for_poll.get(index) {
                    let next = snapshot.selected_upstream == Some(index);
                    if signal.get() != next {
                        signal.set(next);
                    }
                }
            }
        })
        .run();
}
