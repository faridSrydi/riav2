use crate::auth::{is_admin_request, verify_telegram_webapp_init_data};
use crate::WebState;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::{Form, Json};
use chrono::{Datelike, Duration, Utc};
use chrono_tz::Asia::Jakarta;
use serde::Deserialize;
use serde_json::{json, Value};

const SELLER_WEBAPP_HTML: &str = include_str!("../templates/seller_webapp.html");

fn require_admin_sales(
    st: &WebState,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, Json<Value>)> {
    if is_admin_request(headers, &st.config.web_username, &st.config.jwt_secret_key) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "success": false, "message": "Unauthorized" })),
        ))
    }
}

pub async fn seller_webapp_page() -> Html<&'static str> {
    Html(SELLER_WEBAPP_HTML)
}

#[derive(Deserialize)]
pub struct SellerWebAppReq {
    pub init_data: String,
    pub year: Option<i32>,
    pub month: Option<u32>,
}

/// Seller-only authenticated endpoint: verifies Telegram WebApp `initData` HMAC-SHA256
/// and returns strictly ONLY that seller's own sales & activities (never other sellers!).
pub async fn api_seller_webapp_me(
    State(st): State<WebState>,
    Json(req): Json<SellerWebAppReq>,
) -> Response {
    let Ok(tg_user) =
        verify_telegram_webapp_init_data(&req.init_data, &st.config.bot_token, 86400)
    else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "success": false, "message": "Sesi Telegram WebApp tidak valid atau kedaluwarsa." })),
        )
            .into_response();
    };

    let seller_opt = st
        .db
        .get_seller_by_telegram_id(tg_user.id)
        .await
        .ok()
        .flatten();
    let Some(seller) = seller_opt else {
        return Json(json!({
            "success": false,
            "message": "Akun Anda belum terdaftar sebagai seller. Jalankan /join atau /joinpro di grup seller terlebih dahulu."
        }))
        .into_response();
    };

    match st
        .db
        .get_seller_detail(&seller.seller_id, req.year, req.month)
        .await
    {
        Ok(Some(detail)) => Json(json!({ "success": true, "detail": detail })).into_response(),
        Ok(None) => Json(json!({ "success": false, "message": "Data seller tidak ditemukan." }))
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "message": format!("Error: {e}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct SellerWebAppSettleReq {
    pub init_data: String,
}

/// Seller clicks `Sudah Setor` from Telegram Mini App (`/seller-webapp`):
/// verifies HMAC-SHA256 `initData`, locks current unpaid transactions as `Pending`, and notifies Owner PM.
pub async fn api_seller_webapp_settle(
    State(st): State<WebState>,
    Json(req): Json<SellerWebAppSettleReq>,
) -> Response {
    let Ok(tg_user) =
        verify_telegram_webapp_init_data(&req.init_data, &st.config.bot_token, 86400)
    else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "success": false, "message": "Sesi Telegram WebApp tidak valid atau kedaluwarsa." })),
        )
            .into_response();
    };

    let seller_opt = st
        .db
        .get_seller_by_telegram_id(tg_user.id)
        .await
        .ok()
        .flatten();
    let Some(seller) = seller_opt else {
        return Json(json!({
            "success": false,
            "message": "Akun seller tidak ditemukan."
        }))
        .into_response();
    };

    match st.db.create_settlement_request(&seller.seller_id).await {
        Ok(stl) => {
            st.bot.notify_owner_settlement_request(&stl).await;
            let period = cilik_db::format_period_range(&stl.period_start, &stl.period_end);
            Json(json!({
                "success": true,
                "settlement": stl,
                "message": format!(
                    "Pengajuan setoran {} (periode {}, {}) telah dikirim ke Owner untuk konfirmasi.",
                    stl.settlement_id,
                    period,
                    cilik_db::format_idr(stl.amount)
                )
            }))
            .into_response()
        }
        Err(e) => Json(json!({ "success": false, "message": e.to_string() })).into_response(),
    }
}

// ==================== ADMIN SALES ENDPOINTS (JWT PROTECTED) ====================

pub async fn api_sales_overview(
    State(st): State<WebState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st.db.get_sales_overview().await {
        Ok(stats) => Ok(Json(json!({ "success": true, "overview": stats }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct SellersQuery {
    pub search: Option<String>,
    pub status: Option<String>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub sort_by: Option<String>,
    pub page: Option<usize>,
    pub per_page: Option<usize>,
}

pub async fn api_sales_sellers(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<SellersQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(15).clamp(1, 100);
    match st
        .db
        .list_sellers(
            q.search.as_deref(),
            q.status.as_deref(),
            q.date_from.as_deref(),
            q.date_to.as_deref(),
            q.sort_by.as_deref(),
            page,
            per_page,
        )
        .await
    {
        Ok((items, total)) => Ok(Json(json!({
            "success": true,
            "sellers": items,
            "total": total,
            "page": page,
            "per_page": per_page
        }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct SellerDetailQuery {
    pub year: Option<i32>,
    pub month: Option<u32>,
}

pub async fn api_sales_seller_detail(
    State(st): State<WebState>,
    headers: HeaderMap,
    Path(seller_id): Path<String>,
    Query(q): Query<SellerDetailQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st
        .db
        .get_seller_detail(&seller_id, q.year, q.month.filter(|m| *m > 0))
        .await
    {
        Ok(Some(detail)) => Ok(Json(json!({ "success": true, "detail": detail }))),
        Ok(None) => Ok(Json(json!({ "success": false, "message": "Seller tidak ditemukan." }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct SellerStatusForm {
    pub seller_id: String,
    pub status: String,
}

pub async fn api_sales_seller_status(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<SellerStatusForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st.db.set_seller_status(&form.seller_id, &form.status).await {
        Ok(_) => Ok(Json(json!({
            "success": true,
            "message": format!("Status seller {} diubah menjadi {}.", form.seller_id, form.status)
        }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct SellerPayForm {
    pub seller_id: String,
    pub amount: Option<i64>,
    pub mark_all: Option<String>,
}

pub async fn api_sales_seller_pay(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<SellerPayForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    let mark_all = form
        .mark_all
        .as_deref()
        .map(|s| s == "true" || s == "1")
        .unwrap_or(false);
    if mark_all {
        return match st.db.settle_all_unpaid_direct(&form.seller_id).await {
            Ok(stl) => {
                st.bot.notify_seller_settlement_result(&stl, true).await;
                let period = cilik_db::format_period_range(&stl.period_start, &stl.period_end);
                Ok(Json(json!({
                    "success": true,
                    "settlement": stl,
                    "message": format!(
                        "Setoran {} ({} • {} trx • {}) ditandai LUNAS & seller telah diberi notifikasi.",
                        stl.settlement_id,
                        period,
                        stl.tx_count,
                        cilik_db::format_idr(stl.amount)
                    )
                })))
            }
            Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
        };
    }
    let amount = form.amount.unwrap_or(0);
    if amount <= 0 {
        return Ok(Json(json!({ "success": false, "message": "Nominal setoran harus lebih dari 0." })));
    }
    match st
        .db
        .record_seller_payment(&form.seller_id, amount, false)
        .await
    {
        Ok(updated) => Ok(Json(json!({
            "success": true,
            "seller": updated,
            "message": format!(
                "Setoran seller {} tercatat. Sisa tagihan: {}.",
                updated.seller_id,
                cilik_db::format_idr(updated.amount_due)
            )
        }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct SettlementsQuery {
    pub seller_id: Option<String>,
    pub status: Option<String>,
}

pub async fn api_sales_settlements(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<SettlementsQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st
        .db
        .list_settlements(q.seller_id.as_deref(), q.status.as_deref(), 200)
        .await
    {
        Ok(items) => Ok(Json(json!({ "success": true, "settlements": items }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct SettlementActionForm {
    pub settlement_id: String,
    pub action: String, // "approve" | "reject"
}

pub async fn api_sales_settlement_action(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<SettlementActionForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    let approve = form.action.eq_ignore_ascii_case("approve");
    let res = if approve {
        st.db.approve_settlement(&form.settlement_id).await
    } else {
        st.db.reject_settlement(&form.settlement_id).await
    };
    match res {
        Ok(stl) => {
            st.bot.notify_seller_settlement_result(&stl, approve).await;
            let period = cilik_db::format_period_range(&stl.period_start, &stl.period_end);
            let msg = if approve {
                format!(
                    "Setoran {} ({} • {}) dikonfirmasi LUNAS!",
                    stl.settlement_id,
                    period,
                    cilik_db::format_idr(stl.amount)
                )
            } else {
                format!(
                    "Pengajuan setoran {} ditolak & tagihan dikembalikan.",
                    stl.settlement_id
                )
            };
            Ok(Json(json!({ "success": true, "settlement": stl, "message": msg })))
        }
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct ActivitiesQuery {
    pub seller_id: Option<String>,
    pub command: Option<String>,
    pub status: Option<String>,
    pub preset: Option<String>,
    pub month: Option<String>, // YYYY-MM
    pub date_from: Option<String>,
    pub date_to: Option<String>,
}

fn resolve_date_preset(
    preset: Option<&str>,
    month_ym: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
) -> (Option<String>, Option<String>) {
    let now_wib = Utc::now().with_timezone(&Jakarta);
    match preset.unwrap_or("") {
        "today" => {
            let d = now_wib.format("%Y-%m-%d").to_string();
            (Some(d.clone()), Some(d))
        }
        "yesterday" => {
            let d = (now_wib - Duration::days(1)).format("%Y-%m-%d").to_string();
            (Some(d.clone()), Some(d))
        }
        "7d" => (
            Some((now_wib - Duration::days(6)).format("%Y-%m-%d").to_string()),
            Some(now_wib.format("%Y-%m-%d").to_string()),
        ),
        "30d" => (
            Some((now_wib - Duration::days(29)).format("%Y-%m-%d").to_string()),
            Some(now_wib.format("%Y-%m-%d").to_string()),
        ),
        "month" => {
            if let Some(ym) = month_ym.filter(|s| s.len() >= 7) {
                let parts: Vec<i32> = ym.split('-').filter_map(|p| p.parse().ok()).collect();
                if parts.len() >= 2 {
                    let y = parts[0];
                    let m = parts[1].clamp(1, 12) as u32;
                    let last_day = days_in_month(y, m);
                    return (
                        Some(format!("{y:04}-{m:02}-01")),
                        Some(format!("{y:04}-{m:02}-{last_day:02}")),
                    );
                }
            }
            (None, None)
        }
        _ => (
            date_from.filter(|s| !s.trim().is_empty()).map(String::from),
            date_to.filter(|s| !s.trim().is_empty()).map(String::from),
        ),
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

pub async fn api_sales_activities(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<ActivitiesQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    let (df, dt) = resolve_date_preset(
        q.preset.as_deref(),
        q.month.as_deref(),
        q.date_from.as_deref(),
        q.date_to.as_deref(),
    );
    match st
        .db
        .list_activities(
            q.seller_id.as_deref(),
            q.command.as_deref(),
            q.status.as_deref(),
            df.as_deref(),
            dt.as_deref(),
            500,
        )
        .await
    {
        Ok(items) => Ok(Json(json!({ "success": true, "activities": items }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct TransactionsQuery {
    pub seller_id: Option<String>,
    pub year: Option<i32>,
    pub month: Option<u32>,
    pub status: Option<String>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
}

pub async fn api_sales_transactions(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<TransactionsQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st
        .db
        .list_transactions(
            q.seller_id.as_deref(),
            q.year,
            q.month.filter(|m| *m > 0),
            q.status.as_deref(),
            q.date_from.as_deref(),
            q.date_to.as_deref(),
            1000,
        )
        .await
    {
        Ok(items) => Ok(Json(json!({ "success": true, "transactions": items }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct TxStatusForm {
    pub transaction_id: String,
    pub status: String,
    pub rollback: Option<String>,
}

pub async fn api_sales_transaction_status(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<TxStatusForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    let want_rollback = form
        .rollback
        .as_deref()
        .map(|s| s != "false" && s != "0")
        .unwrap_or(true);
    if form.status.eq_ignore_ascii_case("cancelled") && want_rollback {
        return match st
            .bot
            .execute_cancel_transaction_and_rollback(&form.transaction_id)
            .await
        {
            Ok(tx) => Ok(Json(json!({
                "success": true,
                "message": format!(
                    "Transaksi {} dibatalkan, akses/masa aktif user {} di-rollback & tagihan disinkronkan.",
                    tx.transaction_id, tx.target_user_id
                )
            }))),
            Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
        };
    }
    match st
        .db
        .update_transaction_status(&form.transaction_id, &form.status)
        .await
    {
        Ok(true) => Ok(Json(json!({
            "success": true,
            "message": format!("Status transaksi {} diperbarui ke {} & omzet disinkronkan.", form.transaction_id, form.status)
        }))),
        Ok(false) => Ok(Json(json!({ "success": false, "message": "Transaksi tidak ditemukan." }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct TxEditMonthsForm {
    pub transaction_id: String,
    pub months: i64,
}

pub async fn api_sales_transaction_edit_months(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<TxEditMonthsForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st
        .bot
        .execute_change_transaction_months(&form.transaction_id, form.months)
        .await
    {
        Ok((tx, _delta, new_exp)) => {
            let exp_str = new_exp
                .with_timezone(&Jakarta)
                .format("%d-%m-%Y %H:%M WIB")
                .to_string();
            Ok(Json(json!({
                "success": true,
                "transaction": tx,
                "message": format!(
                    "Durasi {} diubah ke {} bulan ({}). Masa aktif user diperbarui ke {} tanpa login ulang.",
                    tx.transaction_id,
                    tx.months,
                    cilik_db::format_idr(tx.price),
                    exp_str
                )
            })))
        }
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct AdjustmentsQuery {
    pub status: Option<String>,
}

pub async fn api_sales_adjustments(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<AdjustmentsQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st.db.list_adjustments(q.status.as_deref(), 100).await {
        Ok(items) => Ok(Json(json!({ "success": true, "adjustments": items }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct AdjustmentActionForm {
    pub adjustment_id: String,
    pub action: String, // "approve" | "reject"
}

pub async fn api_sales_adjustment_action(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<AdjustmentActionForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    let approve = form.action.eq_ignore_ascii_case("approve");
    let Some(adj_cur) = st
        .db
        .get_adjustment_by_id(&form.adjustment_id)
        .await
        .ok()
        .flatten()
    else {
        return Ok(Json(json!({ "success": false, "message": "Data pengajuan tidak ditemukan." })));
    };
    if adj_cur.status != "Pending" {
        return Ok(Json(json!({
            "success": false,
            "message": format!("Pengajuan {} sudah berstatus {}.", adj_cur.adjustment_id, adj_cur.status)
        })));
    }
    if approve {
        let apply_res = if adj_cur.kind == "change_months" {
            st.bot
                .execute_change_transaction_months(&adj_cur.transaction_id, adj_cur.new_months)
                .await
                .map(|_| ())
        } else {
            st.bot
                .execute_cancel_transaction_and_rollback(&adj_cur.transaction_id)
                .await
                .map(|_| ())
        };
        if let Err(e) = apply_res {
            return Ok(Json(json!({ "success": false, "message": e.to_string() })));
        }
        match st
            .db
            .resolve_adjustment_status(&form.adjustment_id, "Approved")
            .await
        {
            Ok(done_adj) => {
                st.bot
                    .update_origin_adjustment_message(&done_adj, true)
                    .await;
                st.bot
                    .notify_seller_adjustment_result(&done_adj, true)
                    .await;
                Ok(Json(json!({
                    "success": true,
                    "adjustment": done_adj,
                    "message": format!("Pengajuan {} disetujui & diterapkan!", done_adj.adjustment_id)
                })))
            }
            Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
        }
    } else {
        match st
            .db
            .resolve_adjustment_status(&form.adjustment_id, "Rejected")
            .await
        {
            Ok(rej_adj) => {
                st.bot
                    .update_origin_adjustment_message(&rej_adj, false)
                    .await;
                st.bot
                    .notify_seller_adjustment_result(&rej_adj, false)
                    .await;
                Ok(Json(json!({
                    "success": true,
                    "adjustment": rej_adj,
                    "message": format!("Pengajuan {} ditolak.", rej_adj.adjustment_id)
                })))
            }
            Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
        }
    }
}

#[derive(Deserialize)]
pub struct TransfersQuery {
    pub status: Option<String>,
}

pub async fn api_sales_transfers(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<TransfersQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st.db.list_account_transfers(q.status.as_deref(), 100).await {
        Ok(items) => Ok(Json(json!({ "success": true, "transfers": items }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct TransferActionForm {
    pub transfer_id: String,
    pub action: String, // "approve" | "reject"
}

pub async fn api_sales_transfer_action(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<TransferActionForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    let approve = form.action.eq_ignore_ascii_case("approve");
    let Some(trf_cur) = st
        .db
        .get_account_transfer_by_id(&form.transfer_id)
        .await
        .ok()
        .flatten()
    else {
        return Ok(Json(json!({ "success": false, "message": "Data pengajuan pindah akun tidak ditemukan." })));
    };
    if trf_cur.status != "Pending" {
        return Ok(Json(json!({
            "success": false,
            "message": format!("Pengajuan {} sudah berstatus {}.", trf_cur.transfer_id, trf_cur.status)
        })));
    }
    if approve {
        match st
            .bot
            .execute_account_transfer(trf_cur.old_user_id, trf_cur.new_user_id)
            .await
        {
            Ok((_plan, rem_secs, new_exp)) => {
                match st
                    .db
                    .resolve_account_transfer_status(&form.transfer_id, "Approved")
                    .await
                {
                    Ok(done_trf) => {
                        st.bot
                            .update_origin_transfer_message(&done_trf, true, Some(new_exp))
                            .await;
                        st.bot
                            .notify_requester_transfer_result(&done_trf, true, Some(new_exp))
                            .await;
                        Ok(Json(json!({
                            "success": true,
                            "transfer": done_trf,
                            "message": format!(
                                "Pindah akun {} disetujui ({} -> {}, sisa {}).",
                                done_trf.transfer_id,
                                done_trf.old_user_id,
                                done_trf.new_user_id,
                                cilik_db::format_remaining_duration(rem_secs)
                            )
                        })))
                    }
                    Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
                }
            }
            Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
        }
    } else {
        match st
            .db
            .resolve_account_transfer_status(&form.transfer_id, "Rejected")
            .await
        {
            Ok(rej_trf) => {
                st.bot
                    .update_origin_transfer_message(&rej_trf, false, None)
                    .await;
                st.bot
                    .notify_requester_transfer_result(&rej_trf, false, None)
                    .await;
                Ok(Json(json!({
                    "success": true,
                    "transfer": rej_trf,
                    "message": format!("Pengajuan pindah akun {} ditolak.", rej_trf.transfer_id)
                })))
            }
            Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
        }
    }
}

#[derive(Deserialize)]
pub struct DirectTransferForm {
    pub old_user_id: i64,
    pub new_user_id: i64,
}

pub async fn api_client_transfer(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<DirectTransferForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st
        .bot
        .execute_account_transfer(form.old_user_id, form.new_user_id)
        .await
    {
        Ok((done_plan, rem_secs, new_exp)) => {
            let _ = st
                .db
                .create_account_transfer_request(
                    st.config.owner_id,
                    "Owner (Portal)",
                    "",
                    form.old_user_id,
                    form.new_user_id,
                    "",
                    &done_plan,
                    rem_secs,
                    "Direct Owner Portal",
                    "Approved",
                    0,
                    0,
                )
                .await;
            let exp_wib = new_exp
                .with_timezone(&Jakarta)
                .format("%d-%m-%Y %H:%M WIB")
                .to_string();
            Ok(Json(json!({
                "success": true,
                "message": format!(
                    "Pindah akun {} -> {} berhasil! Plan {}, sisa {} (exp {} WIB), tagihan seller Rp0.",
                    form.old_user_id,
                    form.new_user_id,
                    done_plan.to_uppercase(),
                    cilik_db::format_remaining_duration(rem_secs),
                    exp_wib
                )
            })))
        }
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct ResetSalesForm {
    pub confirm: String,
}

/// Owner-only reset of all sales/seller tracking data back to 0 (requires exact `confirm == "RESET"`).
pub async fn api_sales_reset_all(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<ResetSalesForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    if form.confirm.trim() != "RESET" {
        return Ok(Json(json!({
            "success": false,
            "message": "Konfirmasi tidak cocok. Ketik tepat 'RESET' untuk mereset seluruh data penjualan."
        })));
    }
    match st.db.reset_all_sales_data().await {
        Ok(()) => {
            tracing::warn!("Admin Portal: seluruh data penjualan & seller direset kembali ke 0.");
            Ok(Json(json!({
                "success": true,
                "message": "Seluruh data penjualan, seller, aktivitas, setoran & koreksi berhasil direset kembali ke 0!"
            })))
        }
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct MonthlyQuery {
    pub year: Option<i32>,
    pub month: Option<u32>,
}

pub async fn api_sales_monthly(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<MonthlyQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    let now_wib = Utc::now().with_timezone(&Jakarta);
    let year = q.year.unwrap_or_else(|| now_wib.year());
    let month = q.month.unwrap_or_else(|| now_wib.month()).clamp(1, 12);
    match st.db.get_monthly_sales_report(year, month).await {
        Ok(report) => Ok(Json(json!({ "success": true, "report": report }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

pub async fn api_sales_get_prices(
    State(st): State<WebState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    match st.db.get_plan_prices().await {
        Ok(prices) => Ok(Json(json!({ "success": true, "prices": prices }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct PlanPricesForm {
    pub small: i64,
    pub smallpro: i64,
}

pub async fn api_sales_set_prices(
    State(st): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<PlanPricesForm>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_admin_sales(&st, &headers)?;
    if form.small < 0 || form.smallpro < 0 {
        return Ok(Json(json!({ "success": false, "message": "Harga plan tidak boleh negatif." })));
    }
    match st.db.set_plan_prices(form.small, form.smallpro).await {
        Ok(prices) => Ok(Json(json!({
            "success": true,
            "prices": prices,
            "message": format!(
                "Harga plan diperbarui: Riaa {}, Riaa Pro {}.",
                cilik_db::format_idr(prices.small),
                cilik_db::format_idr(prices.smallpro)
            )
        }))),
        Err(e) => Ok(Json(json!({ "success": false, "message": e.to_string() }))),
    }
}

// ==================== CSV / EXCEL-READY EXPORT ====================

#[derive(Deserialize)]
pub struct ExportQuery {
    pub kind: String, // sellers | transactions | daily | monthly | yearly | seller_detail
    pub seller_id: Option<String>,
    pub year: Option<i32>,
    pub month: Option<u32>,
    pub status: Option<String>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
}

pub fn csv_escape(field: &str) -> String {
    if field.contains(',') || field.contains('"') || field.contains('\n') || field.contains('\r') {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

pub async fn api_sales_export(
    State(st): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<ExportQuery>,
) -> Response {
    if let Err(err) = require_admin_sales(&st, &headers) {
        return err.into_response();
    }

    let now_wib = Utc::now().with_timezone(&Jakarta);
    let year = q.year.unwrap_or_else(|| now_wib.year());
    let month = q.month.unwrap_or_else(|| now_wib.month()).clamp(1, 12);

    // UTF-8 BOM so Microsoft Excel Indonesia opens Indonesian text & Rupiah cleanly!
    let mut csv = String::from("\u{FEFF}");
    let filename: String;

    match q.kind.as_str() {
        "sellers" => {
            filename = format!("laporan_sellers_{}.csv", now_wib.format("%Y%m%d"));
            csv.push_str("Seller ID,Nama Seller,Username,Telegram ID,Total Transaksi,Total Omzet (IDR),Sudah Disetor (IDR),Harus Dibayar (IDR),Tanggal Terdaftar,Status\n");
            if let Ok((sellers, _)) = st
                .db
                .list_sellers(
                    None,
                    q.status.as_deref(),
                    q.date_from.as_deref(),
                    q.date_to.as_deref(),
                    Some("revenue"),
                    1,
                    200,
                )
                .await
            {
                for s in sellers {
                    csv.push_str(&format!(
                        "{},{},{},{},{},{},{},{},{},{}\n",
                        csv_escape(&s.seller_id),
                        csv_escape(&s.name),
                        csv_escape(&s.username),
                        s.telegram_user_id,
                        s.total_transactions,
                        s.total_revenue,
                        s.paid_amount,
                        s.amount_due,
                        csv_escape(&s.registered_at),
                        csv_escape(&s.status),
                    ));
                }
            }
        }
        "yearly" => {
            filename = format!("laporan_tahunan_{year}.csv");
            csv.push_str("Tahun,Bulan,Total Transaksi Sukses,Total Gagal,Riaa Terjual,Riaa Pro Terjual,Total Omzet (IDR)\n");
            if let Ok(rep) = st.db.get_monthly_sales_report(year, month).await {
                for m in rep.yearly_series {
                    csv.push_str(&format!(
                        "{year},{},{},{},{},{},{}\n",
                        csv_escape(&m.label),
                        m.transactions,
                        m.failed,
                        m.small_sold,
                        m.smallpro_sold,
                        m.revenue
                    ));
                }
            }
        }
        "monthly" => {
            filename = format!("laporan_bulanan_{year}_{month:02}.csv");
            csv.push_str("Transaction ID,Tanggal,Waktu,Seller ID,Nama Seller,Target User ID,Username Tujuan,Command,Plan,Durasi (Bulan),Harga Satuan (IDR),Total Harga (IDR),Status\n");
            if let Ok(txs) = st
                .db
                .list_transactions(
                    q.seller_id.as_deref(),
                    Some(year),
                    Some(month),
                    q.status.as_deref(),
                    None,
                    None,
                    5000,
                )
                .await
            {
                for t in txs {
                    csv.push_str(&format!(
                        "{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                        csv_escape(&t.transaction_id),
                        csv_escape(&t.date_wib),
                        csv_escape(&t.time_wib),
                        csv_escape(&t.seller_id),
                        csv_escape(&t.seller_name),
                        t.target_user_id,
                        csv_escape(&t.target_username),
                        csv_escape(&t.command),
                        csv_escape(&t.plan),
                        t.months,
                        t.unit_price,
                        t.price,
                        csv_escape(&t.status),
                    ));
                }
            }
        }
        "daily" => {
            let today = now_wib.format("%Y-%m-%d").to_string();
            let df = q.date_from.as_deref().unwrap_or(&today);
            let dt = q.date_to.as_deref().unwrap_or(&today);
            filename = format!("laporan_harian_{df}.csv");
            csv.push_str("Transaction ID,Tanggal,Waktu,Seller ID,Nama Seller,Target User ID,Username Tujuan,Command,Plan,Durasi (Bulan),Total Harga (IDR),Status\n");
            if let Ok(txs) = st
                .db
                .list_transactions(
                    q.seller_id.as_deref(),
                    None,
                    None,
                    q.status.as_deref(),
                    Some(df),
                    Some(dt),
                    5000,
                )
                .await
            {
                for t in txs {
                    csv.push_str(&format!(
                        "{},{},{},{},{},{},{},{},{},{},{},{}\n",
                        csv_escape(&t.transaction_id),
                        csv_escape(&t.date_wib),
                        csv_escape(&t.time_wib),
                        csv_escape(&t.seller_id),
                        csv_escape(&t.seller_name),
                        t.target_user_id,
                        csv_escape(&t.target_username),
                        csv_escape(&t.command),
                        csv_escape(&t.plan),
                        t.months,
                        t.price,
                        csv_escape(&t.status),
                    ));
                }
            }
        }
        "seller_detail" => {
            let sid = q.seller_id.as_deref().unwrap_or("unknown");
            filename = format!("laporan_seller_{sid}.csv");
            csv.push_str("Transaction ID,Tanggal,Waktu,Seller ID,Nama Seller,Target User ID,Username Tujuan,Command,Plan,Durasi (Bulan),Harga Satuan (IDR),Total Harga (IDR),Status\n");
            if let Ok(txs) = st
                .db
                .list_transactions(
                    Some(sid),
                    q.year,
                    q.month.filter(|m| *m > 0),
                    None,
                    None,
                    None,
                    5000,
                )
                .await
            {
                for t in txs {
                    csv.push_str(&format!(
                        "{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                        csv_escape(&t.transaction_id),
                        csv_escape(&t.date_wib),
                        csv_escape(&t.time_wib),
                        csv_escape(&t.seller_id),
                        csv_escape(&t.seller_name),
                        t.target_user_id,
                        csv_escape(&t.target_username),
                        csv_escape(&t.command),
                        csv_escape(&t.plan),
                        t.months,
                        t.unit_price,
                        t.price,
                        csv_escape(&t.status),
                    ));
                }
            }
        }
        _ => {
            filename = format!("laporan_transaksi_{}.csv", now_wib.format("%Y%m%d"));
            csv.push_str("Transaction ID,Tanggal,Waktu,Seller ID,Nama Seller,Target User ID,Username Tujuan,Command,Plan,Durasi (Bulan),Harga Satuan (IDR),Total Harga (IDR),Status\n");
            if let Ok(txs) = st
                .db
                .list_transactions(
                    q.seller_id.as_deref(),
                    q.year,
                    q.month.filter(|m| *m > 0),
                    q.status.as_deref(),
                    q.date_from.as_deref(),
                    q.date_to.as_deref(),
                    5000,
                )
                .await
            {
                for t in txs {
                    csv.push_str(&format!(
                        "{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                        csv_escape(&t.transaction_id),
                        csv_escape(&t.date_wib),
                        csv_escape(&t.time_wib),
                        csv_escape(&t.seller_id),
                        csv_escape(&t.seller_name),
                        t.target_user_id,
                        csv_escape(&t.target_username),
                        csv_escape(&t.command),
                        csv_escape(&t.plan),
                        t.months,
                        t.unit_price,
                        t.price,
                        csv_escape(&t.status),
                    ));
                }
            }
        }
    }

    let mut resp = Response::new(axum::body::Body::from(csv));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, disp);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_csv_fields_and_computes_month_days() {
        assert_eq!(csv_escape("Farid"), "Farid");
        assert_eq!(csv_escape("Farid, Jr"), "\"Farid, Jr\"");
        assert_eq!(csv_escape("Say \"Hi\""), "\"Say \"\"Hi\"\"\"");
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2026, 12), 31);
    }
}
