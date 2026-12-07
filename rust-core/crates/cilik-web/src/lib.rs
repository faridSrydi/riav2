pub mod auth;
pub mod sales_api;
pub mod tunnel;

use crate::auth::{
    create_admin_jwt, is_admin_request, verify_telegram_webapp_init_data,
};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Form, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Asia::Jakarta;
use cilik_auth::{AuthManager, CompletedAuth};
use cilik_bot::BotManager;
use cilik_config::AppConfig;
use cilik_db::{AppDatabase, UserbotRecord};
use cilik_plugins::ClientManager;
use cilik_vc_client::VcSidecarClient;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const WEBAPP_HTML: &str = include_str!("../templates/webapp_v2.html");
const LOGIN_HTML: &str = include_str!("../../../../templates/login.html");
const DASHBOARD_HTML: &str = include_str!("../../../../templates/dashboard.html");

#[derive(Clone)]
pub struct WebState {
    pub config: Arc<AppConfig>,
    pub db: AppDatabase,
    pub auth_mgr: Arc<AuthManager>,
    pub clients: ClientManager,
    pub bot: BotManager,
    pub vc_client: VcSidecarClient,
    pub log_tx: broadcast::Sender<String>,
    pub log_history: Arc<Mutex<VecDeque<String>>>,
}

pub fn build_router(state: WebState) -> Router {
    Router::new()
        // Pages
        .route("/login", get(login_page))
        .route("/", get(dashboard_page))
        .route("/webapp", get(webapp_page))
        .route("/seller-webapp", get(sales_api::seller_webapp_page))
        // Seller-only Mini App API (HMAC-SHA256 verified, strictly scoped to own seller_id)
        .route("/api/seller-webapp/me", post(sales_api::api_seller_webapp_me))
        .route("/api/seller-webapp/settle", post(sales_api::api_seller_webapp_settle))
        // Admin Auth
        .route("/api/auth/login", post(api_login))
        .route("/api/auth/logout", post(api_logout))
        // Admin Seller & Sales Tracking API (JWT protected)
        .route("/api/sales/overview", get(sales_api::api_sales_overview))
        .route("/api/sales/sellers", get(sales_api::api_sales_sellers))
        .route("/api/sales/sellers/{seller_id}", get(sales_api::api_sales_seller_detail))
        .route("/api/sales/sellers/status", post(sales_api::api_sales_seller_status))
        .route("/api/sales/sellers/pay", post(sales_api::api_sales_seller_pay))
        .route("/api/sales/settlements", get(sales_api::api_sales_settlements))
        .route("/api/sales/settlements/action", post(sales_api::api_sales_settlement_action))
        .route("/api/sales/activities", get(sales_api::api_sales_activities))
        .route("/api/sales/transactions", get(sales_api::api_sales_transactions))
        .route("/api/sales/transactions/status", post(sales_api::api_sales_transaction_status))
        .route("/api/sales/transactions/edit_months", post(sales_api::api_sales_transaction_edit_months))
        .route("/api/sales/adjustments", get(sales_api::api_sales_adjustments))
        .route("/api/sales/adjustments/action", post(sales_api::api_sales_adjustment_action))
        .route("/api/sales/transfers", get(sales_api::api_sales_transfers))
        .route("/api/sales/transfers/action", post(sales_api::api_sales_transfer_action))
        .route("/api/sales/monthly", get(sales_api::api_sales_monthly))
        .route("/api/sales/prices", get(sales_api::api_sales_get_prices).post(sales_api::api_sales_set_prices))
        .route("/api/sales/export", get(sales_api::api_sales_export))
        .route("/api/sales/reset_all", post(sales_api::api_sales_reset_all))
        // Admin System & Clients
        .route("/api/system/stats", get(api_system_stats))
        .route("/api/system/logs", get(api_system_logs))
        .route("/api/clients", get(api_get_clients))
        .route("/api/clients/action", post(api_client_action))
        .route("/api/clients/expiry", post(api_client_expiry))
        .route("/api/clients/plan", post(api_client_plan))
        .route("/api/clients/activate", post(api_client_activate))
        .route("/api/clients/transfer", post(sales_api::api_client_transfer))
        .route("/api/clients/bulk_restart", post(api_clients_bulk_restart))
        .route("/api/clients/send_dm", post(api_client_send_dm))
        .route("/api/clients/add", post(api_add_client))
        // Prem & Revoked Access
        .route("/api/prem", get(api_get_prem))
        .route("/api/prem/remove", post(api_remove_prem))
        .route("/api/prem/cleanup_stale", post(api_cleanup_stale_prem))
        // Suggestions & Broadcast
        .route("/api/suggestions", get(api_get_suggestions))
        .route("/api/suggestions/delete", post(api_delete_suggestion))
        .route("/api/suggestions/reply", post(api_reply_suggestion))
        .route("/api/broadcast", post(api_broadcast))
        .route("/api/broadcast/status/{job_id}", get(api_broadcast_status))
        // Authenticated Live Logs WebSocket (fixes v1 public leak!)
        .route("/ws/logs", get(ws_logs))
        // Hardened Telegram Mini App API (HMAC-SHA256 initData verified!)
        .route("/api/webapp/user_info", post(api_webapp_user_info))
        .route("/api/webapp/qr/start", post(api_webapp_qr_start))
        .route("/api/webapp/qr/poll", post(api_webapp_qr_poll))
        .route("/api/webapp/otp/send", post(api_webapp_otp_send))
        .route("/api/webapp/otp/resend", post(api_webapp_otp_resend))
        .route("/api/webapp/otp/setup_email", post(api_webapp_setup_email))
        .route("/api/webapp/otp/verify_setup_email", post(api_webapp_verify_setup_email))
        .route("/api/webapp/otp/verify", post(api_webapp_otp_verify))
        .route("/api/webapp/2fa/verify", post(api_webapp_2fa_verify))
        .with_state(state)
}

pub async fn serve(state: WebState, cancel: CancellationToken) -> anyhow::Result<()> {
    tunnel::spawn_cloudflared_supervisor(
        Arc::clone(&state.config),
        state.db.clone(),
        cancel.clone(),
    );

    let addr = format!("{}:{}", state.config.web_host, state.config.web_port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!(%addr, "Axum Web Dashboard & Telegram Mini App listening");

    let app = build_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            cancel.cancelled().await;
        })
        .await?;
    Ok(())
}

// ==================== PAGES ====================

async fn login_page(State(st): State<WebState>, headers: HeaderMap) -> Response {
    if is_admin_request(&headers, &st.config.web_username, &st.config.jwt_secret_key) {
        return Redirect::to("/").into_response();
    }
    Html(LOGIN_HTML).into_response()
}

async fn dashboard_page(State(st): State<WebState>, headers: HeaderMap) -> Response {
    if !is_admin_request(&headers, &st.config.web_username, &st.config.jwt_secret_key) {
        return Redirect::to("/login").into_response();
    }
    Html(DASHBOARD_HTML).into_response()
}

async fn webapp_page() -> Html<&'static str> {
    Html(WEBAPP_HTML)
}

// ==================== ADMIN AUTH ====================

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

async fn api_login(State(st): State<WebState>, Form(form): Form<LoginForm>) -> Response {
    if form.username == st.config.web_username && form.password == st.config.web_password {
        match create_admin_jwt(&form.username, &st.config.jwt_secret_key) {
            Ok(token) => {
                let secure_flag = if st.config.cookie_secure { "; Secure" } else { "" };
                let cookie = format!(
                    "access_token={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=86400{secure_flag}"
                );
                let mut resp = Json(json!({ "success": true, "message": "Login berhasil" })).into_response();
                if let Ok(val) = HeaderValue::from_str(&cookie) {
                    resp.headers_mut().insert(header::SET_COOKIE, val);
                }
                return resp;
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "success": false, "message": format!("JWT error: {e}") })),
                )
                    .into_response();
            }
        }
    }

    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "success": false, "message": "Username atau Password salah!" })),
    )
        .into_response()
}

async fn api_logout() -> Response {
    let mut resp = Json(json!({ "success": true, "message": "Logout berhasil" })).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("access_token=; HttpOnly; Path=/; Max-Age=0"),
    );
    resp
}

fn require_admin(st: &WebState, headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    if is_admin_request(headers, &st.config.web_username, &st.config.jwt_secret_key) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "success": false, "detail": "Not authenticated" })),
        ))
    }
}

// ==================== SYSTEM STATS ====================

#[derive(Debug, Default)]
struct HostMetrics {
    cpu_pct: f64,
    cpu_cores: usize,
    load_avg: String,
    ram_pct: f64,
    ram_total_gb: f64,
    ram_free_gb: f64,
    proc_rss_mb: f64,
    disk_pct: f64,
    disk_total_gb: f64,
    disk_used_gb: f64,
    disk_avail_gb: f64,
    host_uptime_secs: u64,
    os_name: String,
}

fn parse_proc_meminfo(contents: &str) -> (f64, f64, f64) {
    let mut total_kb: f64 = 0.0;
    let mut avail_kb: f64 = 0.0;
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0);
        }
    }
    let total_gb = total_kb / (1024.0 * 1024.0);
    let free_gb = avail_kb / (1024.0 * 1024.0);
    let ram_pct = if total_gb > 0.0 {
        ((total_gb - free_gb) / total_gb) * 100.0
    } else {
        0.0
    };
    (ram_pct, total_gb, free_gb)
}

fn collect_host_metrics() -> HostMetrics {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let mut m = HostMetrics {
        os_name: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        cpu_cores,
        load_avg: "-".to_string(),
        ..Default::default()
    };

    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        let (ram_pct, total_gb, free_gb) = parse_proc_meminfo(&meminfo);
        m.ram_pct = ram_pct;
        m.ram_total_gb = total_gb;
        m.ram_free_gb = free_gb;
    }

    if let Ok(loadavg) = std::fs::read_to_string("/proc/loadavg") {
        let cols: Vec<&str> = loadavg.split_whitespace().collect();
        if cols.len() >= 3 {
            m.load_avg = format!("{} / {} / {}", cols[0], cols[1], cols[2]);
            let load1 = cols[0].parse::<f64>().unwrap_or(0.0);
            m.cpu_pct = ((load1 / (cpu_cores as f64).max(1.0)) * 100.0).clamp(0.0, 100.0);
        }
    }

    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(kb) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
                {
                    m.proc_rss_mb = kb / 1024.0;
                }
                break;
            }
        }
    }

    if let Ok(up) = std::fs::read_to_string("/proc/uptime") {
        if let Some(secs) = up
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<f64>().ok())
        {
            m.host_uptime_secs = secs.max(0.0) as u64;
        }
    }

    if let Ok(os_rel) = std::fs::read_to_string("/etc/os-release") {
        for line in os_rel.lines() {
            if let Some(pretty) = line.strip_prefix("PRETTY_NAME=") {
                m.os_name = pretty.trim_matches('"').to_string();
                break;
            }
        }
    }

    #[cfg(target_os = "linux")]
    if let Ok(out) = std::process::Command::new("df").args(["-k", "/"]).output() {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = stdout.lines().nth(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 5 {
                    let tot_kb = cols[1].parse::<f64>().unwrap_or(0.0);
                    let used_kb = cols[2].parse::<f64>().unwrap_or(0.0);
                    let avail_kb = cols[3].parse::<f64>().unwrap_or(0.0);
                    let pct = cols[4].trim_end_matches('%').parse::<f64>().unwrap_or(0.0);
                    m.disk_total_gb = tot_kb / (1024.0 * 1024.0);
                    m.disk_used_gb = used_kb / (1024.0 * 1024.0);
                    m.disk_avail_gb = avail_kb / (1024.0 * 1024.0);
                    m.disk_pct = pct;
                }
            }
        }
    }

    m
}

async fn api_system_stats(
    State(st): State<WebState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;

    let host = collect_host_metrics();

    let db_connected = st.db.ping_mongo().await;
    let redis_connected = st.db.ping_redis().await;
    let vc_health = st.vc_client.health().await.ok();

    let all_bots = st.db.get_userbots().await.unwrap_or_default();
    let prem_list = st.db.get_prem().await.unwrap_or_default();
    let revoked_list = st.db.get_revoked().await.unwrap_or_default();
    let mut plan_small = 0usize;
    let mut plan_pro = 0usize;
    let mut exp_expired = 0usize;
    let mut exp_soon_3d = 0usize;
    let mut exp_week_7d = 0usize;
    let mut exp_month_30d = 0usize;
    let mut exp_long = 0usize;
    let now = Utc::now();

    for b in &all_bots {
        let p = st
            .db
            .get_plan(b.user_id)
            .await
            .unwrap_or_else(|_| "small".into());
        if p.to_ascii_lowercase().contains("pro") {
            plan_pro += 1;
        } else {
            plan_small += 1;
        }
        match st.db.get_date_end(b.user_id).await.ok().flatten() {
            None => exp_expired += 1,
            Some(dt) => {
                let rem_hours = (dt - now).num_hours();
                if rem_hours <= 0 {
                    exp_expired += 1;
                } else if rem_hours <= 72 {
                    exp_soon_3d += 1;
                } else if rem_hours <= 168 {
                    exp_week_7d += 1;
                } else if rem_hours <= 720 {
                    exp_month_30d += 1;
                } else {
                    exp_long += 1;
                }
            }
        }
    }
    let active_clients = st.clients.active_count();
    let total_clients = all_bots.len();
    let offline_clients = total_clients.saturating_sub(active_clients);
    let raw_top_cmds = st.db.get_top_commands(50).await.unwrap_or_default();
    let total_cmd_executions: i64 = raw_top_cmds.iter().map(|c| c.count).sum();

    let mut plugin_agg: HashMap<&'static str, (i64, usize)> = HashMap::new();
    let top_commands: Vec<Value> = raw_top_cmds
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let plugin = cilik_plugins::plugins::command_plugin_category(&item.cmd);
            let ent = plugin_agg.entry(plugin).or_insert((0, 0));
            ent.0 += item.count;
            ent.1 += 1;
            let share_pct = if total_cmd_executions > 0 {
                ((item.count as f64 / total_cmd_executions as f64) * 1000.0).round() / 10.0
            } else {
                0.0
            };
            json!({
                "rank": idx + 1,
                "cmd": item.cmd,
                "plugin": plugin,
                "count": item.count,
                "share_pct": share_pct,
            })
        })
        .collect();

    let mut plugin_rows: Vec<(&'static str, i64, usize)> = plugin_agg
        .into_iter()
        .map(|(p, (cnt, uniq))| (p, cnt, uniq))
        .collect();
    plugin_rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let top_plugins: Vec<Value> = plugin_rows
        .into_iter()
        .enumerate()
        .map(|(idx, (plugin, count, commands_count))| {
            let share_pct = if total_cmd_executions > 0 {
                ((count as f64 / total_cmd_executions as f64) * 1000.0).round() / 10.0
            } else {
                0.0
            };
            json!({
                "rank": idx + 1,
                "plugin": plugin,
                "commands_count": commands_count,
                "count": count,
                "share_pct": share_pct,
            })
        })
        .collect();

    let tunnel_url = st
        .db
        .get_var("SYSTEM", "WEB_APP_URL")
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| st.config.web_app_url.clone());

    let ram_used_gb = (host.ram_total_gb - host.ram_free_gb).max(0.0);

    Ok(Json(json!({
        "system": {
            "cpu": (host.cpu_pct * 10.0).round() / 10.0,
            "cpu_cores": host.cpu_cores,
            "load_avg": host.load_avg,
            "ram": (host.ram_pct * 10.0).round() / 10.0,
            "ram_total": (host.ram_total_gb * 100.0).round() / 100.0,
            "ram_used": (ram_used_gb * 100.0).round() / 100.0,
            "ram_free": (host.ram_free_gb * 100.0).round() / 100.0,
            "proc_rss_mb": (host.proc_rss_mb * 10.0).round() / 10.0,
            "disk": (host.disk_pct * 10.0).round() / 10.0,
            "disk_total": (host.disk_total_gb * 100.0).round() / 100.0,
            "disk_used": (host.disk_used_gb * 100.0).round() / 100.0,
            "disk_avail": (host.disk_avail_gb * 100.0).round() / 100.0,
            "bot_uptime_secs": st.clients.uptime_secs(),
            "host_uptime_secs": host.host_uptime_secs,
            "os": host.os_name,
            "tunnel_url": tunnel_url,
            "engine": "RIA V2 Core"
        },
        "db_connected": db_connected,
        "redis_connected": redis_connected,
        "vc_sidecar_connected": vc_health.is_some(),
        "vc_active_calls": vc_health.as_ref().map(|h| h.active_calls).unwrap_or(0),
        "vc_active_engines": vc_health.as_ref().map(|h| h.active_engines).unwrap_or(0),
        "active_clients": active_clients,
        "offline_clients": offline_clients,
        "total_clients": total_clients,
        "prem_count": prem_list.len(),
        "revoked_count": revoked_list.len(),
        "total_cmd_executions": total_cmd_executions,
        "top_commands": top_commands,
        "top_plugins": top_plugins,
        "plan_stats": { "small": plan_small, "pro": plan_pro },
        "exp_buckets": {
            "expired": exp_expired,
            "soon_3d": exp_soon_3d,
            "week_7d": exp_week_7d,
            "month_30d": exp_month_30d,
            "long": exp_long
        }
    })))
}

// ==================== CLIENTS CRUD ====================

async fn api_get_clients(
    State(st): State<WebState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let all_bots = st.db.get_userbots().await.unwrap_or_default();
    let mut out = Vec::with_capacity(all_bots.len());
    for bot in all_bots {
        let uid = bot.user_id;
        let expiry = st
            .db
            .get_date_end(uid)
            .await
            .ok()
            .flatten()
            .map(|dt| dt.to_rfc3339());
        let plan = st.db.get_plan(uid).await.unwrap_or_else(|_| "small".into());
        out.push(json!({
            "user_id": uid,
            "api_id": bot.api_id,
            "is_active": st.clients.is_online(uid),
            "expiry": expiry,
            "plan": plan,
            "worker_id": 0
        }));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
struct ClientActionForm {
    user_id: i64,
    action: String,
}

async fn api_client_action(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<ClientActionForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    match form.action.as_str() {
        "start" | "restart" => {
            let Some(rec) = st.db.get_ubot(form.user_id).await.ok().flatten() else {
                return Ok(Json(json!({ "success": false, "message": "Client tidak ditemukan di DB." })));
            };
            match st.clients.hot_add_client(rec).await {
                Ok(_) => Ok(Json(json!({ "success": true, "message": format!("Client {} aktif (hot-reloaded tanpa restart server!).", form.user_id) }))),
                Err(e) => Ok(Json(json!({ "success": false, "message": format!("Gagal start client: {e}") }))),
            }
        }
        "stop" => {
            st.clients.hot_remove_client(form.user_id).await;
            let _ = st.db.remove_active_client(form.user_id).await;
            Ok(Json(json!({ "success": true, "message": format!("Client {} dihentikan secara instan.", form.user_id) })))
        }
        "delete" => {
            st.clients.hot_remove_client(form.user_id).await;
            let _ = st.db.remove_active_client(form.user_id).await;
            let _ = st.db.remove_ubot(form.user_id).await;
            let _ = st.db.remove_date_end(form.user_id).await;
            Ok(Json(json!({ "success": true, "message": format!("Client {} dihapus permanen.", form.user_id) })))
        }
        other => Ok(Json(json!({ "success": false, "message": format!("Aksi tidak dikenal: {other}") }))),
    }
}

#[derive(Deserialize)]
struct ClientExpiryForm {
    user_id: i64,
    expiry_date: String,
}

async fn api_client_expiry(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<ClientExpiryForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let Some(dt_utc) = parse_expiry_to_utc(&form.expiry_date) else {
        return Ok(Json(json!({ "success": false, "message": "Format tanggal tidak valid." })));
    };
    if let Err(e) = st.db.set_date_end(form.user_id, dt_utc).await {
        return Ok(Json(json!({ "success": false, "message": format!("Gagal: {e}") })));
    }
    st.clients.set_expiry_cache(form.user_id, Some(dt_utc));
    let jkt = dt_utc.with_timezone(&Jakarta);

    if dt_utc <= Utc::now() && !st.config.is_admin(form.user_id) {
        st.bot
            .expire_and_unload_user(form.user_id, Some(dt_utc))
            .await;
        return Ok(Json(json!({
            "success": true,
            "message": format!("Masa aktif {} diakhiri ({} WIB) & client langsung dihentikan.", form.user_id, jkt.format("%d-%m-%Y %H:%M"))
        })));
    }

    Ok(Json(json!({
        "success": true,
        "message": format!("Masa aktif {} diperbarui ke: {} WIB", form.user_id, jkt.format("%d-%m-%Y %H:%M"))
    })))
}

#[derive(Deserialize)]
struct AddClientForm {
    user_id: i64,
    api_id: i32,
    api_hash: String,
    session_string: String,
}

async fn api_add_client(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<AddClientForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    if let Err(e) = st
        .db
        .add_ubot(form.user_id, form.api_id, &form.api_hash, &form.session_string, None)
        .await
    {
        return Ok(Json(json!({ "success": false, "message": format!("DB error: {e}") })));
    }
    let rec = UserbotRecord {
        user_id: form.user_id,
        api_id: form.api_id,
        api_hash: form.api_hash,
        session_string: form.session_string,
        grammers_session: None,
    };
    match st.clients.hot_add_client(rec).await {
        Ok(_) => Ok(Json(json!({ "success": true, "message": format!("Client {} berhasil ditambahkan & langsung online.", form.user_id) }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": format!("Tersimpan ke DB, tetapi gagal start: {e}") }))),
    }
}

#[derive(Deserialize)]
struct ClientPlanForm {
    user_id: i64,
    plan: String,
}

async fn api_client_plan(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<ClientPlanForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let normalized = if cilik_db::is_pro_plan(&form.plan) {
        "joinpro"
    } else {
        "join"
    };
    if let Err(e) = st.db.set_plan(form.user_id, normalized).await {
        return Ok(Json(json!({ "success": false, "message": format!("Gagal ubah paket: {e}") })));
    }
    st.clients
        .hot_cache()
        .set_plan(form.user_id, normalized.to_string());
    Ok(Json(json!({
        "success": true,
        "message": format!("Paket user {} berhasil diubah ke {}.", form.user_id, cilik_db::plan_display_label(normalized))
    })))
}

#[derive(Deserialize)]
struct ActivateUserForm {
    user_id: i64,
    plan: String,
    days: i64,
}

async fn api_client_activate(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<ActivateUserForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let days = form.days.clamp(1, 3650);
    let plan = if cilik_db::is_pro_plan(&form.plan) {
        "joinpro"
    } else {
        "join"
    };
    let base = st
        .db
        .get_date_end(form.user_id)
        .await
        .ok()
        .flatten()
        .filter(|d| *d > Utc::now())
        .unwrap_or_else(Utc::now);
    let new_exp = base + chrono::Duration::days(days);
    let _ = st.db.add_prem(form.user_id).await;
    let _ = st.db.set_plan(form.user_id, plan).await;
    st.clients.hot_cache().set_plan(form.user_id, plan.to_string());
    if let Err(e) = st.db.set_date_end(form.user_id, new_exp).await {
        return Ok(Json(json!({ "success": false, "message": format!("Gagal simpan masa aktif: {e}") })));
    }
    st.clients.set_expiry_cache(form.user_id, Some(new_exp));
    let jkt = new_exp.with_timezone(&Jakarta);
    let bot_uname = st.config.username_bot.trim().trim_start_matches('@');
    let _ = st
        .bot
        .send_html(
            form.user_id,
            &format!(
                "✅ <b>Akses {} Aktif</b>\n• <b>Masa Aktif:</b> <code>{} WIB</code>\n\nKetik <code>/buatbot</code> di @{bot_uname} untuk memulai pemasangan.",
                cilik_db::plan_display_label(plan),
                jkt.format("%d-%m-%Y %H:%M")
            ),
        )
        .await;
    Ok(Json(json!({
        "success": true,
        "message": format!("User {} diaktifkan ({}, {} hari, exp {} WIB).", form.user_id, cilik_db::plan_display_label(plan), days, jkt.format("%d-%m-%Y %H:%M"))
    })))
}

#[derive(Deserialize)]
struct BulkRestartForm {
    mode: String,
}

async fn api_clients_bulk_restart(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<BulkRestartForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let all_bots = st.db.get_userbots().await.unwrap_or_default();
    let restart_all = form.mode == "all";
    let mut started = 0usize;
    let mut failed = 0usize;
    for rec in all_bots {
        if !restart_all && st.clients.is_online(rec.user_id) {
            continue;
        }
        match st.clients.hot_add_client(rec).await {
            Ok(_) => started += 1,
            Err(_) => failed += 1,
        }
    }
    Ok(Json(json!({
        "success": true,
        "message": format!("Bulk start selesai: {} berhasil online, {} gagal.", started, failed)
    })))
}

#[derive(Deserialize)]
struct SendDmForm {
    user_id: i64,
    text: String,
}

async fn api_client_send_dm(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<SendDmForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    if form.text.trim().is_empty() {
        return Ok(Json(json!({ "success": false, "message": "Pesan tidak boleh kosong." })));
    }
    match st.bot.send_html(form.user_id, form.text.trim()).await {
        Ok(_) => Ok(Json(json!({ "success": true, "message": format!("Pesan terkirim ke {}.", form.user_id) }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": format!("Gagal kirim pesan: {e}") }))),
    }
}

async fn api_get_prem(
    State(st): State<WebState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let prem_ids = st.db.get_prem().await.unwrap_or_default();
    let revoked_ids = st.db.get_revoked().await.unwrap_or_default();
    let mut prem_items = Vec::with_capacity(prem_ids.len());
    for uid in prem_ids {
        let plan = st.db.get_plan(uid).await.unwrap_or_else(|_| "small".into());
        let expiry = st
            .db
            .get_date_end(uid)
            .await
            .ok()
            .flatten()
            .map(|d| d.to_rfc3339());
        prem_items.push(json!({
            "user_id": uid,
            "plan": plan,
            "expiry": expiry,
            "has_ubot": st.db.get_ubot(uid).await.ok().flatten().is_some(),
            "is_online": st.clients.is_online(uid)
        }));
    }
    Ok(Json(json!({
        "prem": prem_items,
        "revoked": revoked_ids
    })))
}

#[derive(Deserialize)]
struct RemovePremForm {
    user_id: i64,
}

async fn api_remove_prem(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<RemovePremForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let _ = st.db.remove_prem(form.user_id).await;
    Ok(Json(json!({
        "success": true,
        "message": format!("Akses prem user {} dicabut.", form.user_id)
    })))
}

async fn api_cleanup_stale_prem(
    State(st): State<WebState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let prem_uids = st.db.get_prem().await.unwrap_or_default();
    let now = Utc::now();
    let mut removed_no_exp = 0usize;
    let mut removed_expired = 0usize;
    let mut kept = 0usize;

    for uid in prem_uids {
        if st.config.is_admin(uid) {
            kept += 1;
            continue;
        }
        match st.db.get_date_end(uid).await.ok().flatten() {
            Some(exp) if exp > now => {
                kept += 1;
            }
            Some(_) => {
                let _ = st.db.remove_prem(uid).await;
                removed_expired += 1;
            }
            None => {
                let _ = st.db.remove_prem(uid).await;
                removed_no_exp += 1;
            }
        }
    }

    let total_removed = removed_no_exp + removed_expired;
    Ok(Json(json!({
        "success": true,
        "removed_total": total_removed,
        "removed_no_exp": removed_no_exp,
        "removed_expired": removed_expired,
        "kept": kept,
        "message": format!(
            "Selesai! {} akses prem dibersihkan ({} tanpa EXP, {} expired). Sisa {} prem aktif.",
            total_removed, removed_no_exp, removed_expired, kept
        )
    })))
}

// ==================== SUGGESTIONS & BROADCAST ====================

async fn api_get_suggestions(
    State(st): State<WebState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let list = st.db.get_suggestions().await.unwrap_or_default();
    Ok(Json(serde_json::to_value(list).unwrap_or(json!([]))))
}

#[derive(Deserialize)]
struct DeleteSuggestionForm {
    id: String,
}

async fn api_delete_suggestion(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<DeleteSuggestionForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    match st.db.delete_suggestion(&form.id).await {
        Ok(_) => Ok(Json(json!({ "success": true, "message": "Saran berhasil dihapus." }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": format!("Gagal: {e}") }))),
    }
}

#[derive(Deserialize)]
struct ReplySuggestionForm {
    saran_id: String,
    user_id: i64,
    reply_text: String,
}

async fn api_reply_suggestion(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<ReplySuggestionForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let saran = st.db.find_suggestion_by_id(&form.saran_id).await.ok().flatten();
    let ticket_tag = saran
        .as_ref()
        .filter(|s| !s.ticket_id.is_empty())
        .map(|s| format!("#{}", s.ticket_id))
        .unwrap_or_else(|| "#ticket".to_string());
    let orig = saran.map(|s| s.text).unwrap_or_default();
    let formatted = format!(
        "<b>{ticket_tag}</b>\n\n<b>Balasan untuk saran Anda:</b>\n<i>\"{orig}\"</i>\n\n<b>Balasan:</b>\n{}",
        form.reply_text
    );
    match st.bot.send_html(form.user_id, &formatted).await {
        Ok(_) => Ok(Json(json!({ "success": true, "message": "Balasan berhasil dikirim." }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": format!("Gagal mengirim balasan: {e}") }))),
    }
}

#[derive(Deserialize)]
struct BroadcastForm {
    #[serde(rename = "type")]
    btype: String,
    #[serde(alias = "message")]
    text: String,
}

async fn api_broadcast(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<BroadcastForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let trimmed = form.text.trim();
    if trimmed.is_empty() {
        return Ok(Json(json!({
            "success": false,
            "message": "Isi pesan broadcast tidak boleh kosong."
        })));
    }
    match form.btype.as_str() {
        "bot" | "users" | "all_bot_users" | "all" | "worker" | "groups" => {
            let progress = st
                .bot
                .start_broadcast_job(&form.btype, trimmed.to_string())
                .await;
            Ok(Json(json!({
                "success": true,
                "job_id": progress.job_id,
                "progress": progress,
                "message": format!("Broadcast dimulai ({} target).", progress.total)
            })))
        }
        _ => Ok(Json(json!({
            "success": false,
            "message": "Tipe broadcast tidak didukung."
        }))),
    }
}

async fn api_broadcast_status(
    State(st): State<WebState>,
    headers: HeaderMap,
    axum::extract::Path(job_id): axum::extract::Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    match st.bot.get_broadcast_job(&job_id) {
        Some(progress) => Ok(Json(json!({
            "success": true,
            "progress": progress
        }))),
        None => Ok(Json(json!({
            "success": false,
            "message": "Job broadcast tidak ditemukan."
        }))),
    }
}

// ==================== AUTHENTICATED WEBSOCKET LIVE LOGS ====================

async fn api_system_logs(
    State(st): State<WebState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin(&st, &headers)?;
    let lines: Vec<String> = st
        .log_history
        .lock()
        .map(|g| g.iter().cloned().collect())
        .unwrap_or_default();
    Ok(Json(json!({ "success": true, "lines": lines })))
}

async fn ws_logs(
    State(st): State<WebState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !is_admin_request(&headers, &st.config.web_username, &st.config.jwt_secret_key) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    let rx = st.log_tx.subscribe();
    let history: Vec<String> = st
        .log_history
        .lock()
        .map(|g| g.iter().cloned().collect())
        .unwrap_or_default();
    ws.on_upgrade(move |socket| handle_ws_logs(socket, rx, history))
}

async fn handle_ws_logs(
    mut socket: WebSocket,
    mut rx: broadcast::Receiver<String>,
    history: Vec<String>,
) {
    let replayed = history.len();
    for line in history {
        if socket.send(Message::Text(line.into())).await.is_err() {
            return;
        }
    }
    let banner = format!(
        "[SYSTEM] Live Console RIA V2 terhubung (memuat {replayed} baris log terbaru — streaming real-time aktif)"
    );
    if socket.send(Message::Text(banner.into())).await.is_err() {
        return;
    }

    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(20));
    heartbeat.tick().await;

    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(line) => {
                        if socket.send(Message::Text(line.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        let warn_line = format!("[WARN] Melewati {skipped} baris log karena antrean penuh.");
                        if socket.send(Message::Text(warn_line.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = heartbeat.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(p))) => {
                        if socket.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

// ==================== HARDENED TELEGRAM MINI APP API (QR + EMAIL OTP + RESEND) ====================

#[derive(Deserialize)]
struct WebAppInitReq {
    init_data: String,
}

#[derive(Deserialize)]
struct WebAppQrStartReq {
    init_data: String,
    api_id: Option<i32>,
    api_hash: Option<String>,
}

#[derive(Deserialize)]
struct WebAppOtpSendReq {
    init_data: String,
    phone_number: String,
    api_id: Option<i32>,
    api_hash: Option<String>,
}

#[derive(Deserialize)]
struct WebAppEmailReq {
    init_data: String,
    email: String,
}

#[derive(Deserialize)]
struct WebAppCodeReq {
    init_data: String,
    code: String,
}

#[derive(Deserialize)]
struct WebAppPasswordReq {
    init_data: String,
    password: String,
}

async fn verify_premium_webapp_user(st: &WebState, init_data: &str) -> Result<i64, String> {
    let user = verify_telegram_webapp_init_data(init_data, &st.config.bot_token, 3600)
        .map_err(|e| e.to_string())?;
    if st.config.is_admin(user.id) {
        return Ok(user.id);
    }
    let prem = st.db.get_prem().await.map_err(|e| e.to_string())?;
    if !prem.contains(&user.id) {
        return Err(
            "Akun Anda belum melakukan pembayaran atau tidak memiliki akses premium.".to_string(),
        );
    }
    let exp = st.db.get_date_end(user.id).await.map_err(|e| e.to_string())?;
    if cilik_plugins::manager::is_subscription_expired(exp, Utc::now()) {
        let _ = st.db.remove_prem(user.id).await;
        return Err(
            "Masa aktif paket Anda telah habis atau tidak valid. Silakan perpanjang terlebih dahulu."
                .to_string(),
        );
    }
    Ok(user.id)
}

async fn finalize_new_userbot(
    st: &WebState,
    requester_uid: i64,
    completed: CompletedAuth,
) -> Result<(), String> {
    if !st.config.is_admin(requester_uid) && completed.user_id != requester_uid {
        return Err(
            "Akun Telegram yang di-login tidak cocok dengan akun yang membuka bot! Harap login menggunakan akun Anda sendiri yang sudah terdaftar."
                .to_string(),
        );
    }

    st.db
        .add_ubot(
            completed.user_id,
            completed.api_id,
            &completed.api_hash,
            &completed.session_string,
            Some(&completed.grammers_snapshot_b64),
        )
        .await
        .map_err(|e| e.to_string())?;

    let rec = UserbotRecord {
        user_id: completed.user_id,
        api_id: completed.api_id,
        api_hash: completed.api_hash,
        session_string: completed.session_string,
        grammers_session: Some(completed.grammers_snapshot_b64),
    };
    st.clients
        .hot_add_client(rec)
        .await
        .map_err(|e| e.to_string())?;

    let _ = st.db.remove_prem(completed.user_id).await;
    let _ = st.db.remove_revoked(completed.user_id).await;
    let prefs = st.clients.get_prefixes(completed.user_id);
    let raw_pfx = prefs
        .iter()
        .find(|p| !p.is_empty() && !p.eq_ignore_ascii_case("none"))
        .map(|s| s.as_str())
        .unwrap_or(if prefs.iter().any(|p| p.is_empty() || p.eq_ignore_ascii_case("none")) {
            ""
        } else {
            "!"
        });
    let pfx = raw_pfx
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let _ = st
        .bot
        .send_html(
            completed.user_id,
            &format!(
                "<b>Userbot berhasil diaktifkan.</b>\nKetik <code>{pfx}ping</code> atau <code>{pfx}help</code> untuk mulai menggunakan."
            ),
        )
        .await;
    Ok(())
}

async fn api_webapp_user_info(
    State(st): State<WebState>,
    Json(req): Json<WebAppInitReq>,
) -> Json<Value> {
    let tg_user = match verify_telegram_webapp_init_data(&req.init_data, &st.config.bot_token, 3600) {
        Ok(u) => u,
        Err(e) => return Json(json!({ "success": false, "message": e.to_string() })),
    };
    let full_name = tg_user.full_name();
    let uid = tg_user.id;

    if let Err(msg) = verify_premium_webapp_user(&st, &req.init_data).await {
        return Json(json!({
            "success": false,
            "user_id": uid,
            "name": full_name,
            "message": msg
        }));
    }

    let expiry = st
        .db
        .get_date_end(uid)
        .await
        .ok()
        .flatten()
        .map(|d| d.with_timezone(&Jakarta).format("%d-%m-%Y").to_string())
        .unwrap_or_else(|| "Tanpa Expiry".to_string());
    let plan = st.db.get_plan(uid).await.unwrap_or_else(|_| "small".into());

    Json(json!({
        "success": true,
        "user_id": uid,
        "name": full_name,
        "plan": plan.to_uppercase(),
        "expiry": expiry
    }))
}

async fn api_webapp_qr_start(
    State(st): State<WebState>,
    Json(req): Json<WebAppQrStartReq>,
) -> Json<Value> {
    let uid = match verify_premium_webapp_user(&st, &req.init_data).await {
        Ok(id) => id,
        Err(msg) => return Json(json!({ "success": false, "message": msg })),
    };
    let api_id = req.api_id.unwrap_or(st.config.api_id);
    let api_hash = req.api_hash.unwrap_or_else(|| st.config.api_hash.clone());

    match st.auth_mgr.start_qr_login(uid, api_id, &api_hash).await {
        Ok(outcome) => Json(json!({ "success": true, "data": outcome })),
        Err(e) => Json(json!({ "success": false, "message": e.to_string() })),
    }
}

async fn api_webapp_qr_poll(
    State(st): State<WebState>,
    Json(req): Json<WebAppInitReq>,
) -> Json<Value> {
    let uid = match verify_premium_webapp_user(&st, &req.init_data).await {
        Ok(id) => id,
        Err(msg) => return Json(json!({ "success": false, "message": msg })),
    };

    match st.auth_mgr.poll_qr_login(uid).await {
        Ok((outcome, Some(completed))) => match finalize_new_userbot(&st, uid, completed).await {
            Ok(_) => Json(json!({ "success": true, "data": outcome })),
            Err(e) => Json(json!({ "success": false, "message": e })),
        },
        Ok((outcome, None)) => Json(json!({ "success": true, "data": outcome })),
        Err(e) => Json(json!({ "success": false, "message": e.to_string() })),
    }
}

async fn api_webapp_otp_send(
    State(st): State<WebState>,
    Json(req): Json<WebAppOtpSendReq>,
) -> Json<Value> {
    let uid = match verify_premium_webapp_user(&st, &req.init_data).await {
        Ok(id) => id,
        Err(msg) => return Json(json!({ "success": false, "message": msg })),
    };
    let api_id = req.api_id.unwrap_or(st.config.api_id);
    let api_hash = req.api_hash.unwrap_or_else(|| st.config.api_hash.clone());

    match st
        .auth_mgr
        .start_phone_login(uid, api_id, &api_hash, &req.phone_number)
        .await
    {
        Ok(outcome) => Json(json!({ "success": true, "data": outcome })),
        Err(e) => Json(json!({ "success": false, "message": e.to_string() })),
    }
}

async fn api_webapp_otp_resend(
    State(st): State<WebState>,
    Json(req): Json<WebAppInitReq>,
) -> Json<Value> {
    let uid = match verify_premium_webapp_user(&st, &req.init_data).await {
        Ok(id) => id,
        Err(msg) => return Json(json!({ "success": false, "message": msg })),
    };

    match st.auth_mgr.resend_phone_code(uid).await {
        Ok(outcome) => Json(json!({ "success": true, "data": outcome })),
        Err(e) => Json(json!({ "success": false, "message": e.to_string() })),
    }
}

async fn api_webapp_setup_email(
    State(st): State<WebState>,
    Json(req): Json<WebAppEmailReq>,
) -> Json<Value> {
    let uid = match verify_premium_webapp_user(&st, &req.init_data).await {
        Ok(id) => id,
        Err(msg) => return Json(json!({ "success": false, "message": msg })),
    };

    match st.auth_mgr.send_setup_email_code(uid, &req.email).await {
        Ok(outcome) => Json(json!({ "success": true, "data": outcome })),
        Err(e) => Json(json!({ "success": false, "message": e.to_string() })),
    }
}

async fn api_webapp_verify_setup_email(
    State(st): State<WebState>,
    Json(req): Json<WebAppCodeReq>,
) -> Json<Value> {
    let uid = match verify_premium_webapp_user(&st, &req.init_data).await {
        Ok(id) => id,
        Err(msg) => return Json(json!({ "success": false, "message": msg })),
    };

    match st.auth_mgr.verify_setup_email_code(uid, &req.code).await {
        Ok(outcome) => Json(json!({ "success": true, "data": outcome })),
        Err(e) => Json(json!({ "success": false, "message": e.to_string() })),
    }
}

async fn api_webapp_otp_verify(
    State(st): State<WebState>,
    Json(req): Json<WebAppCodeReq>,
) -> Json<Value> {
    let uid = match verify_premium_webapp_user(&st, &req.init_data).await {
        Ok(id) => id,
        Err(msg) => return Json(json!({ "success": false, "message": msg })),
    };

    match st.auth_mgr.verify_otp_code(uid, &req.code).await {
        Ok((outcome, Some(completed))) => match finalize_new_userbot(&st, uid, completed).await {
            Ok(_) => Json(json!({ "success": true, "data": outcome })),
            Err(e) => Json(json!({ "success": false, "message": e })),
        },
        Ok((outcome, None)) => Json(json!({ "success": true, "data": outcome })),
        Err(e) => Json(json!({ "success": false, "message": e.to_string() })),
    }
}

async fn api_webapp_2fa_verify(
    State(st): State<WebState>,
    Json(req): Json<WebAppPasswordReq>,
) -> Json<Value> {
    let uid = match verify_premium_webapp_user(&st, &req.init_data).await {
        Ok(id) => id,
        Err(msg) => return Json(json!({ "success": false, "message": msg })),
    };

    match st.auth_mgr.verify_2fa_password(uid, &req.password).await {
        Ok((outcome, completed)) => match finalize_new_userbot(&st, uid, completed).await {
            Ok(_) => Json(json!({ "success": true, "data": outcome })),
            Err(e) => Json(json!({ "success": false, "message": e })),
        },
        Err(e) => {
            warn!(user_id = uid, error = %e, "2FA verification failed");
            Json(json!({ "success": false, "message": e.to_string() }))
        }
    }
}

fn parse_expiry_to_utc(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(raw, fmt) {
            return Jakarta
                .from_local_datetime(&naive)
                .single()
                .map(|d| d.with_timezone(&Utc));
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let naive = date.and_hms_opt(0, 0, 0)?;
        return Jakarta
            .from_local_datetime(&naive)
            .single()
            .map(|d| d.with_timezone(&Utc));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_proc_meminfo() {
        let sample = "MemTotal:        4194304 kB\nMemFree:          524288 kB\nMemAvailable:    2097152 kB\n";
        let (pct, total_gb, free_gb) = parse_proc_meminfo(sample);
        assert!((total_gb - 4.0).abs() < 0.01);
        assert!((free_gb - 2.0).abs() < 0.01);
        assert!((pct - 50.0).abs() < 0.01);
    }

    #[test]
    fn parses_expiry_formats() {
        assert!(parse_expiry_to_utc("2026-12-31").is_some());
        assert!(parse_expiry_to_utc("2026-12-31T12:30:00Z").is_some());
        assert!(parse_expiry_to_utc("invalid-date").is_none());
    }
}
