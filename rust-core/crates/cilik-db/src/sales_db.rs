use crate::AppDatabase;
use anyhow::Result;
use bson::{doc, DateTime as BsonDateTime, Document};
use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};
use chrono_tz::Asia::Jakarta;
use futures::TryStreamExt;
use mongodb::options::{FindOptions, IndexOptions, ReturnDocument};
use mongodb::{Collection, IndexModel};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const DEFAULT_PRICE_SMALL_IDR: i64 = 15_000;
pub const DEFAULT_PRICE_SMALLPRO_IDR: i64 = 25_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SellerRecord {
    pub seller_id: String,
    pub telegram_user_id: i64,
    pub username: String,
    pub name: String,
    pub registered_at: String,
    pub registered_ts: i64,
    pub total_transactions: i64,
    pub total_revenue: i64,
    pub paid_amount: i64,
    pub amount_due: i64,
    pub status: String, // "Active" | "Inactive"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SellerActivity {
    pub activity_id: String,
    pub seller_id: String,
    pub seller_name: String,
    pub seller_telegram_id: i64,
    pub command: String,
    pub target_user_id: i64,
    pub target_username: String,
    pub target_name: String,
    pub plan: String,
    pub months: i64,
    pub date_wib: String, // YYYY-MM-DD
    pub time_wib: String, // HH:MM:SS
    pub created_ts: i64,
    pub status: String, // "Success" | "Failed" | "Pending"
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SellerTransaction {
    pub transaction_id: String,
    pub source_key: String,
    pub seller_id: String,
    pub seller_name: String,
    pub seller_telegram_id: i64,
    pub target_user_id: i64,
    pub target_username: String,
    pub target_name: String,
    pub plan: String, // "small" | "smallpro"
    pub command: String,
    pub months: i64,
    pub unit_price: i64,
    pub price: i64, // total snapshot = unit_price * months
    pub date_wib: String,
    pub time_wib: String,
    pub year: i32,
    pub month: u32, // 1..=12
    pub created_ts: i64,
    pub status: String,            // "Success" | "Failed" | "Pending" | "Cancelled"
    pub settlement_id: String,     // "" if unpaid, else "STL-0001"
    pub settlement_status: String, // "Unpaid" | "Pending" | "Settled"
    pub prev_date_end_ts: Option<i64>,
    pub had_prem_before: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SellerAdjustment {
    pub adjustment_id: String,  // "ADJ-0001"
    pub transaction_id: String, // "TRX-YYYYMMDD-00001"
    pub seller_id: String,
    pub seller_name: String,
    pub seller_telegram_id: i64,
    pub target_user_id: i64,
    pub target_username: String,
    pub plan: String,
    pub kind: String, // "cancel" | "change_months"
    pub old_months: i64,
    pub new_months: i64, // 0 if cancel
    pub old_price: i64,
    pub new_price: i64, // 0 if cancel
    pub reason: String,
    pub status: String, // "Pending" | "Approved" | "Rejected" | "AutoUndone" | "AutoUpgraded"
    pub requested_at: String,
    pub resolved_at: String,
    pub created_ts: i64,
    pub origin_chat_id: i64,
    pub origin_message_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountTransferRequest {
    pub transfer_id: String, // "TRF-0001"
    pub requester_id: i64,
    pub requester_name: String,
    pub seller_id: String,
    pub old_user_id: i64,
    pub new_user_id: i64,
    pub new_username: String,
    pub plan: String,
    pub remaining_secs: i64,
    pub old_status_note: String,
    pub status: String, // "Pending" | "Approved" | "Rejected"
    pub requested_at: String,
    pub resolved_at: String,
    pub created_ts: i64,
    pub origin_chat_id: i64,
    pub origin_message_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SellerSettlement {
    pub settlement_id: String,
    pub seller_id: String,
    pub seller_name: String,
    pub seller_telegram_id: i64,
    pub period_start: String, // YYYY-MM-DD (WIB)
    pub period_end: String,   // YYYY-MM-DD (WIB)
    pub tx_count: i64,
    pub tx_ids: Vec<String>,
    pub amount: i64,
    pub status: String,       // "Pending" | "Approved" | "Rejected"
    pub requested_at: String, // YYYY-MM-DD HH:MM:SS WIB
    pub confirmed_at: String, // "" when Pending, else YYYY-MM-DD HH:MM:SS WIB
    pub created_ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanPrices {
    pub small: i64,
    pub smallpro: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyRevenuePoint {
    pub date: String,
    pub revenue: i64,
    pub transactions: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlyPoint {
    pub month: u32,
    pub label: String,
    pub revenue: i64,
    pub transactions: i64,
    pub failed: i64,
    pub small_sold: i64,
    pub smallpro_sold: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SellerRankingRow {
    pub rank: usize,
    pub seller_id: String,
    pub seller_name: String,
    pub username: String,
    pub telegram_user_id: i64,
    pub total_transactions: i64,
    pub small_sold: i64,
    pub smallpro_sold: i64,
    pub total_revenue: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SalesOverviewStats {
    pub total_sellers: i64,
    pub active_sellers: i64,
    pub total_transactions: i64,
    pub total_revenue: i64,
    pub today_revenue: i64,
    pub month_revenue: i64,
    pub month_transactions: i64,
    pub top_seller_name: String,
    pub top_seller_id: String,
    pub top_seller_revenue: i64,
    pub small_sold: i64,
    pub smallpro_sold: i64,
    pub small_revenue: i64,
    pub smallpro_revenue: i64,
    pub daily_series: Vec<DailyRevenuePoint>,
    pub monthly_series: Vec<MonthlyPoint>,
    pub seller_performance: Vec<SellerRankingRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlyComparison {
    pub current_month_revenue: i64,
    pub prev_month_revenue: i64,
    pub mom_growth_pct: f64,
    pub same_month_prev_year_revenue: i64,
    pub yoy_growth_pct: f64,
    pub ytd_revenue: i64,
    pub highest_revenue_month: String,
    pub highest_revenue_amount: i64,
    pub highest_tx_month: String,
    pub highest_tx_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlySalesReport {
    pub year: i32,
    pub month: u32,
    pub month_name: String,
    pub total_revenue: i64,
    pub total_success: i64,
    pub total_failed: i64,
    pub active_sellers_count: i64,
    pub avg_transaction_value: i64,
    pub small_sold: i64,
    pub smallpro_sold: i64,
    pub yearly_series: Vec<MonthlyPoint>,
    pub ranking: Vec<SellerRankingRow>,
    pub comparison: MonthlyComparison,
    pub transactions: Vec<SellerTransaction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SellerDetailReport {
    pub seller: SellerRecord,
    pub success_count: i64,
    pub failed_count: i64,
    pub total_revenue: i64,
    pub avg_transaction: i64,
    pub small_sold: i64,
    pub smallpro_sold: i64,
    pub today_revenue: i64,
    pub month_revenue: i64,
    pub month_transactions: i64,
    pub unpaid_period_start: Option<String>,
    pub unpaid_period_end: Option<String>,
    pub unpaid_tx_count: i64,
    pub unpaid_amount: i64,
    pub pending_settlement: Option<SellerSettlement>,
    pub settlements: Vec<SellerSettlement>,
    pub monthly_performance: Vec<MonthlyPoint>,
    pub activities: Vec<SellerActivity>,
    pub transactions: Vec<SellerTransaction>,
}

pub fn month_name_id(month: u32) -> &'static str {
    match month {
        1 => "Januari",
        2 => "Februari",
        3 => "Maret",
        4 => "April",
        5 => "Mei",
        6 => "Juni",
        7 => "Juli",
        8 => "Agustus",
        9 => "September",
        10 => "Oktober",
        11 => "November",
        12 => "Desember",
        _ => "-",
    }
}

pub fn format_idr(amount: i64) -> String {
    let neg = amount < 0;
    let digits = amount.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 4);
    for (i, ch) in digits.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push('.');
        }
        out.push(ch);
    }
    let rev: String = out.chars().rev().collect();
    if neg {
        format!("-Rp{rev}")
    } else {
        format!("Rp{rev}")
    }
}

pub fn calculate_sale_amount(unit_price: i64, months: i64) -> i64 {
    unit_price.max(0).saturating_mul(months.clamp(1, 12))
}

fn short_month_id(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "Mei",
        6 => "Jun",
        7 => "Jul",
        8 => "Agu",
        9 => "Sep",
        10 => "Okt",
        11 => "Nov",
        12 => "Des",
        _ => "-",
    }
}

/// Format `"YYYY-MM-DD"` into human-readable Indonesian short date (`"05 Des 2026"`).
pub fn format_wib_date_short(date_wib: &str) -> String {
    let parts: Vec<&str> = date_wib.trim().split('-').collect();
    if parts.len() == 3 {
        if let (Ok(y), Ok(m), Ok(d)) = (
            parts[0].parse::<i32>(),
            parts[1].parse::<u32>(),
            parts[2].parse::<u32>(),
        ) {
            return format!("{d:02} {} {y}", short_month_id(m));
        }
    }
    date_wib.to_string()
}

/// Format a settlement date range (`"01 Des 2026 – 05 Des 2026"`, or single day if equal).
pub fn format_period_range(start: &str, end: &str) -> String {
    let s = start.trim();
    let e = end.trim();
    if s.is_empty() && e.is_empty() {
        return "-".to_string();
    }
    if s.is_empty() {
        return format_wib_date_short(e);
    }
    if e.is_empty() || s == e {
        return format_wib_date_short(s);
    }
    format!("{} – {}", format_wib_date_short(s), format_wib_date_short(e))
}

/// Format remaining seconds nicely in Indonesian (`"18 hari 5 jam"`, `"12 jam 30 menit"`, etc.).
pub fn format_remaining_duration(secs: i64) -> String {
    let s = secs.max(0);
    let days = s / 86_400;
    let hours = (s % 86_400) / 3_600;
    let mins = (s % 3_600) / 60;
    if days > 0 && hours > 0 {
        format!("{days} hari {hours} jam")
    } else if days > 0 {
        format!("{days} hari")
    } else if hours > 0 && mins > 0 {
        format!("{hours} jam {mins} menit")
    } else if hours > 0 {
        format!("{hours} jam")
    } else {
        format!("{} menit", mins.max(1))
    }
}

/// Pure check for whether a transaction qualifies for instant Auto-Undo by the seller
/// without Owner approval: within 10 minutes, Unpaid, new buyer (not renewal), and buyer has not created a userbot yet.
pub fn is_auto_undo_eligible(
    tx: &SellerTransaction,
    now_ts: i64,
    buyer_has_ubot: bool,
) -> bool {
    if tx.status != "Success" {
        return false;
    }
    if !(tx.settlement_status.is_empty() || tx.settlement_status == "Unpaid") {
        return false;
    }
    if tx.had_prem_before || buyer_has_ubot {
        return false;
    }
    let age_secs = now_ts.saturating_sub(tx.created_ts);
    (0..=600).contains(&age_secs)
}

fn growth_pct(current: i64, previous: i64) -> f64 {
    if previous <= 0 {
        if current > 0 {
            100.0
        } else {
            0.0
        }
    } else {
        (((current - previous) as f64 / previous as f64) * 1000.0).round() / 10.0
    }
}

fn doc_i64(d: &Document, k: &str) -> i64 {
    d.get_i64(k)
        .or_else(|_| d.get_i32(k).map(|v| v as i64))
        .or_else(|_| d.get_f64(k).map(|v| v as i64))
        .unwrap_or(0)
}

fn doc_seller(d: &Document) -> SellerRecord {
    let total_revenue = doc_i64(d, "total_revenue");
    let paid_amount = doc_i64(d, "paid_amount");
    SellerRecord {
        seller_id: d.get_str("seller_id").unwrap_or("").to_string(),
        telegram_user_id: doc_i64(d, "telegram_user_id"),
        username: d.get_str("username").unwrap_or("").to_string(),
        name: d.get_str("name").unwrap_or("Seller").to_string(),
        registered_at: d.get_str("registered_at").unwrap_or("").to_string(),
        registered_ts: doc_i64(d, "registered_ts"),
        total_transactions: doc_i64(d, "total_transactions"),
        total_revenue,
        paid_amount,
        amount_due: (total_revenue - paid_amount).max(0),
        status: d.get_str("status").unwrap_or("Active").to_string(),
    }
}

fn doc_activity(d: &Document) -> SellerActivity {
    SellerActivity {
        activity_id: d.get_str("activity_id").unwrap_or("").to_string(),
        seller_id: d.get_str("seller_id").unwrap_or("").to_string(),
        seller_name: d.get_str("seller_name").unwrap_or("").to_string(),
        seller_telegram_id: doc_i64(d, "seller_telegram_id"),
        command: d.get_str("command").unwrap_or("").to_string(),
        target_user_id: doc_i64(d, "target_user_id"),
        target_username: d.get_str("target_username").unwrap_or("").to_string(),
        target_name: d.get_str("target_name").unwrap_or("").to_string(),
        plan: d.get_str("plan").unwrap_or("").to_string(),
        months: doc_i64(d, "months"),
        date_wib: d.get_str("date_wib").unwrap_or("").to_string(),
        time_wib: d.get_str("time_wib").unwrap_or("").to_string(),
        created_ts: doc_i64(d, "created_ts"),
        status: d.get_str("status").unwrap_or("Failed").to_string(),
        note: d.get_str("note").unwrap_or("").to_string(),
    }
}

fn doc_transaction(d: &Document) -> SellerTransaction {
    SellerTransaction {
        transaction_id: d.get_str("transaction_id").unwrap_or("").to_string(),
        source_key: d.get_str("source_key").unwrap_or("").to_string(),
        seller_id: d.get_str("seller_id").unwrap_or("").to_string(),
        seller_name: d.get_str("seller_name").unwrap_or("").to_string(),
        seller_telegram_id: doc_i64(d, "seller_telegram_id"),
        target_user_id: doc_i64(d, "target_user_id"),
        target_username: d.get_str("target_username").unwrap_or("").to_string(),
        target_name: d.get_str("target_name").unwrap_or("").to_string(),
        plan: d.get_str("plan").unwrap_or("small").to_string(),
        command: d.get_str("command").unwrap_or("/small").to_string(),
        months: doc_i64(d, "months").max(1),
        unit_price: doc_i64(d, "unit_price"),
        price: doc_i64(d, "price"),
        date_wib: d.get_str("date_wib").unwrap_or("").to_string(),
        time_wib: d.get_str("time_wib").unwrap_or("").to_string(),
        year: doc_i64(d, "year") as i32,
        month: doc_i64(d, "month") as u32,
        created_ts: doc_i64(d, "created_ts"),
        status: d.get_str("status").unwrap_or("Success").to_string(),
        settlement_id: d.get_str("settlement_id").unwrap_or("").to_string(),
        settlement_status: d.get_str("settlement_status").unwrap_or("Unpaid").to_string(),
        prev_date_end_ts: d.get_i64("prev_date_end_ts").ok(),
        had_prem_before: d.get_bool("had_prem_before").unwrap_or(false),
    }
}

fn doc_adjustment(d: &Document) -> SellerAdjustment {
    SellerAdjustment {
        adjustment_id: d.get_str("adjustment_id").unwrap_or("").to_string(),
        transaction_id: d.get_str("transaction_id").unwrap_or("").to_string(),
        seller_id: d.get_str("seller_id").unwrap_or("").to_string(),
        seller_name: d.get_str("seller_name").unwrap_or("").to_string(),
        seller_telegram_id: doc_i64(d, "seller_telegram_id"),
        target_user_id: doc_i64(d, "target_user_id"),
        target_username: d.get_str("target_username").unwrap_or("").to_string(),
        plan: d.get_str("plan").unwrap_or("small").to_string(),
        kind: d.get_str("kind").unwrap_or("cancel").to_string(),
        old_months: doc_i64(d, "old_months"),
        new_months: doc_i64(d, "new_months"),
        old_price: doc_i64(d, "old_price"),
        new_price: doc_i64(d, "new_price"),
        reason: d.get_str("reason").unwrap_or("").to_string(),
        status: d.get_str("status").unwrap_or("Pending").to_string(),
        requested_at: d.get_str("requested_at").unwrap_or("").to_string(),
        resolved_at: d.get_str("resolved_at").unwrap_or("").to_string(),
        created_ts: doc_i64(d, "created_ts"),
        origin_chat_id: doc_i64(d, "origin_chat_id"),
        origin_message_id: doc_i64(d, "origin_message_id"),
    }
}

fn doc_transfer(d: &Document) -> AccountTransferRequest {
    AccountTransferRequest {
        transfer_id: d.get_str("transfer_id").unwrap_or("").to_string(),
        requester_id: doc_i64(d, "requester_id"),
        requester_name: d.get_str("requester_name").unwrap_or("").to_string(),
        seller_id: d.get_str("seller_id").unwrap_or("").to_string(),
        old_user_id: doc_i64(d, "old_user_id"),
        new_user_id: doc_i64(d, "new_user_id"),
        new_username: d.get_str("new_username").unwrap_or("").to_string(),
        plan: d.get_str("plan").unwrap_or("small").to_string(),
        remaining_secs: doc_i64(d, "remaining_secs"),
        old_status_note: d.get_str("old_status_note").unwrap_or("").to_string(),
        status: d.get_str("status").unwrap_or("Pending").to_string(),
        requested_at: d.get_str("requested_at").unwrap_or("").to_string(),
        resolved_at: d.get_str("resolved_at").unwrap_or("").to_string(),
        created_ts: doc_i64(d, "created_ts"),
        origin_chat_id: doc_i64(d, "origin_chat_id"),
        origin_message_id: doc_i64(d, "origin_message_id"),
    }
}

fn doc_settlement(d: &Document) -> SellerSettlement {
    let tx_ids = d
        .get_array("tx_ids")
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    SellerSettlement {
        settlement_id: d.get_str("settlement_id").unwrap_or("").to_string(),
        seller_id: d.get_str("seller_id").unwrap_or("").to_string(),
        seller_name: d.get_str("seller_name").unwrap_or("").to_string(),
        seller_telegram_id: doc_i64(d, "seller_telegram_id"),
        period_start: d.get_str("period_start").unwrap_or("").to_string(),
        period_end: d.get_str("period_end").unwrap_or("").to_string(),
        tx_count: doc_i64(d, "tx_count"),
        tx_ids,
        amount: doc_i64(d, "amount"),
        status: d.get_str("status").unwrap_or("Pending").to_string(),
        requested_at: d.get_str("requested_at").unwrap_or("").to_string(),
        confirmed_at: d.get_str("confirmed_at").unwrap_or("").to_string(),
        created_ts: doc_i64(d, "created_ts"),
    }
}

fn parse_wib_date_bounds(date_from: Option<&str>, date_to: Option<&str>) -> (Option<i64>, Option<i64>) {
    let parse_one = |s: &str, end_of_day: bool| -> Option<i64> {
        let trimmed = s.trim();
        let parts: Vec<i32> = trimmed.split('-').filter_map(|p| p.parse().ok()).collect();
        if parts.len() != 3 {
            return None;
        }
        let (h, m, sec) = if end_of_day { (23, 59, 59) } else { (0, 0, 0) };
        Jakarta
            .with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, h, m, sec)
            .single()
            .map(|dt| dt.with_timezone(&Utc).timestamp())
    };
    (
        date_from.and_then(|s| parse_one(s, false)),
        date_to.and_then(|s| parse_one(s, true)),
    )
}

impl AppDatabase {
    fn sellers_coll(&self) -> Collection<Document> {
        self.db_bot().collection("sellers")
    }
    fn seller_activities_coll(&self) -> Collection<Document> {
        self.db_bot().collection("seller_activities")
    }
    fn seller_transactions_coll(&self) -> Collection<Document> {
        self.db_bot().collection("seller_transactions")
    }
    fn plan_prices_coll(&self) -> Collection<Document> {
        self.db_bot().collection("plan_prices")
    }
    fn seller_settlements_coll(&self) -> Collection<Document> {
        self.db_bot().collection("seller_settlements")
    }
    fn seller_adjustments_coll(&self) -> Collection<Document> {
        self.db_bot().collection("seller_adjustments")
    }
    fn account_transfers_coll(&self) -> Collection<Document> {
        self.db_bot().collection("account_transfers")
    }
    fn sales_counters_coll(&self) -> Collection<Document> {
        self.db_bot().collection("sales_counters")
    }

    /// Create all required indexes and seed default plan prices (idempotent, safe to call at startup).
    pub async fn ensure_sales_indexes(&self) -> Result<()> {
        let unique_opts = IndexOptions::builder().unique(true).build();
        let _ = self
            .sellers_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "telegram_user_id": 1 })
                    .options(unique_opts.clone())
                    .build(),
            )
            .await;
        let _ = self
            .sellers_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "seller_id": 1 })
                    .options(unique_opts.clone())
                    .build(),
            )
            .await;
        let _ = self
            .sellers_coll()
            .create_index(IndexModel::builder().keys(doc! { "total_revenue": -1 }).build())
            .await;

        let _ = self
            .seller_activities_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "seller_id": 1, "created_ts": -1 })
                    .build(),
            )
            .await;
        let _ = self
            .seller_activities_coll()
            .create_index(IndexModel::builder().keys(doc! { "created_ts": -1 }).build())
            .await;

        let _ = self
            .seller_transactions_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "source_key": 1 })
                    .options(unique_opts.clone())
                    .build(),
            )
            .await;
        let _ = self
            .seller_transactions_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "year": 1, "month": 1, "created_ts": -1 })
                    .build(),
            )
            .await;
        let _ = self
            .seller_transactions_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "seller_id": 1, "year": 1, "month": 1 })
                    .build(),
            )
            .await;
        let _ = self
            .seller_transactions_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "status": 1, "created_ts": -1 })
                    .build(),
            )
            .await;

        let _ = self
            .plan_prices_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "plan": 1 })
                    .options(unique_opts.clone())
                    .build(),
            )
            .await;

        let _ = self
            .seller_transactions_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "seller_id": 1, "status": 1, "settlement_status": 1 })
                    .build(),
            )
            .await;
        let _ = self
            .seller_settlements_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "settlement_id": 1 })
                    .options(unique_opts.clone())
                    .build(),
            )
            .await;
        let _ = self
            .seller_settlements_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "seller_id": 1, "created_ts": -1 })
                    .build(),
            )
            .await;
        let _ = self
            .seller_settlements_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "status": 1, "created_ts": -1 })
                    .build(),
            )
            .await;

        let _ = self
            .seller_adjustments_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "adjustment_id": 1 })
                    .options(unique_opts.clone())
                    .build(),
            )
            .await;
        let _ = self
            .seller_adjustments_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "transaction_id": 1, "status": 1 })
                    .build(),
            )
            .await;
        let _ = self
            .seller_adjustments_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "status": 1, "created_ts": -1 })
                    .build(),
            )
            .await;

        let _ = self
            .account_transfers_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "transfer_id": 1 })
                    .options(unique_opts)
                    .build(),
            )
            .await;
        let _ = self
            .account_transfers_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "old_user_id": 1, "status": 1 })
                    .build(),
            )
            .await;
        let _ = self
            .account_transfers_coll()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "status": 1, "created_ts": -1 })
                    .build(),
            )
            .await;

        // Seed default plan prices if not configured yet
        let now_str = Utc::now()
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();
        for (plan, default_price) in [
            ("small", DEFAULT_PRICE_SMALL_IDR),
            ("smallpro", DEFAULT_PRICE_SMALLPRO_IDR),
        ] {
            let _ = self
                .plan_prices_coll()
                .update_one(
                    doc! { "plan": plan },
                    doc! {
                        "$setOnInsert": {
                            "plan": plan,
                            "price": default_price,
                            "updated_at": &now_str,
                        }
                    },
                )
                .upsert(true)
                .await;
        }
        Ok(())
    }

    async fn next_sequence(&self, seq_name: &str) -> Result<i64> {
        let updated = self
            .sales_counters_coll()
            .find_one_and_update(
                doc! { "_id": seq_name },
                doc! { "$inc": { "seq": 1_i64 } },
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await?;
        Ok(updated.map(|d| doc_i64(&d, "seq")).unwrap_or(1))
    }

    /// Automatically register a seller on first `/small` or `/smallpro`, or update their name/username.
    /// Guaranteed 1 record per Telegram User ID (never duplicates).
    pub async fn upsert_seller(
        &self,
        telegram_user_id: i64,
        username: &str,
        name: &str,
    ) -> Result<SellerRecord> {
        let clean_name = if name.trim().is_empty() {
            format!("Seller {telegram_user_id}")
        } else {
            name.trim().to_string()
        };
        let clean_uname = username.trim().trim_start_matches('@').to_string();

        if let Some(existing) = self
            .sellers_coll()
            .find_one(doc! { "telegram_user_id": telegram_user_id })
            .await?
        {
            let _ = self
                .sellers_coll()
                .update_one(
                    doc! { "telegram_user_id": telegram_user_id },
                    doc! { "$set": { "name": &clean_name, "username": &clean_uname } },
                )
                .await;
            let mut rec = doc_seller(&existing);
            rec.name = clean_name;
            rec.username = clean_uname;
            return Ok(rec);
        }

        let seq = self.next_sequence("seller_id").await?;
        let seller_id = format!("SLR-{seq:04}");
        let now_utc = Utc::now();
        let now_wib = now_utc.with_timezone(&Jakarta);
        let registered_at = now_wib.format("%Y-%m-%d %H:%M:%S WIB").to_string();
        let registered_ts = now_utc.timestamp();

        let doc = doc! {
            "seller_id": &seller_id,
            "telegram_user_id": telegram_user_id,
            "username": &clean_uname,
            "name": &clean_name,
            "registered_at": &registered_at,
            "registered_ts": registered_ts,
            "total_transactions": 0_i64,
            "total_revenue": 0_i64,
            "paid_amount": 0_i64,
            "status": "Active",
            "created_at": BsonDateTime::from_millis(now_utc.timestamp_millis()),
        };

        // Handle rare concurrent race on unique `telegram_user_id` index
        if let Err(_) = self.sellers_coll().insert_one(doc).await {
            if let Some(existing) = self
                .sellers_coll()
                .find_one(doc! { "telegram_user_id": telegram_user_id })
                .await?
            {
                return Ok(doc_seller(&existing));
            }
        }

        Ok(SellerRecord {
            seller_id,
            telegram_user_id,
            username: clean_uname,
            name: clean_name,
            registered_at,
            registered_ts,
            total_transactions: 0,
            total_revenue: 0,
            paid_amount: 0,
            amount_due: 0,
            status: "Active".to_string(),
        })
    }

    pub async fn get_seller_by_telegram_id(&self, telegram_user_id: i64) -> Result<Option<SellerRecord>> {
        let found = self
            .sellers_coll()
            .find_one(doc! { "telegram_user_id": telegram_user_id })
            .await?;
        Ok(found.map(|d| doc_seller(&d)))
    }

    pub async fn get_seller_by_id(&self, seller_id: &str) -> Result<Option<SellerRecord>> {
        let found = self
            .sellers_coll()
            .find_one(doc! { "seller_id": seller_id })
            .await?;
        Ok(found.map(|d| doc_seller(&d)))
    }

    pub async fn set_seller_status(&self, seller_id: &str, status: &str) -> Result<()> {
        let norm = if status.eq_ignore_ascii_case("inactive") {
            "Inactive"
        } else {
            "Active"
        };
        self.sellers_coll()
            .update_one(
                doc! { "seller_id": seller_id },
                doc! { "$set": { "status": norm } },
            )
            .await?;
        Ok(())
    }

    /// Record a seller settlement payment (reduces `amount_due = total_revenue - paid_amount`).
    pub async fn record_seller_payment(&self, seller_id: &str, amount: i64, mark_all: bool) -> Result<SellerRecord> {
        let Some(seller) = self.get_seller_by_id(seller_id).await? else {
            anyhow::bail!("Seller tidak ditemukan.");
        };
        let new_paid = if mark_all {
            seller.total_revenue
        } else {
            (seller.paid_amount + amount.max(0)).min(seller.total_revenue)
        };
        self.sellers_coll()
            .update_one(
                doc! { "seller_id": seller_id },
                doc! { "$set": { "paid_amount": new_paid } },
            )
            .await?;
        let mut updated = seller;
        updated.paid_amount = new_paid;
        updated.amount_due = (updated.total_revenue - new_paid).max(0);
        Ok(updated)
    }

    // ==================== PLAN PRICES ====================

    pub async fn get_plan_prices(&self) -> Result<PlanPrices> {
        let mut small = DEFAULT_PRICE_SMALL_IDR;
        let mut smallpro = DEFAULT_PRICE_SMALLPRO_IDR;
        let mut updated_at = "-".to_string();

        let mut cursor = self.plan_prices_coll().find(doc! {}).await?;
        while let Some(d) = cursor.try_next().await? {
            let plan = d.get_str("plan").unwrap_or("");
            let price = doc_i64(&d, "price").max(0);
            if let Ok(u) = d.get_str("updated_at") {
                updated_at = u.to_string();
            }
            if plan.eq_ignore_ascii_case("small") {
                small = price;
            } else if plan.eq_ignore_ascii_case("smallpro") {
                smallpro = price;
            }
        }
        Ok(PlanPrices {
            small,
            smallpro,
            updated_at,
        })
    }

    pub async fn set_plan_prices(&self, small: i64, smallpro: i64) -> Result<PlanPrices> {
        if small < 0 || smallpro < 0 {
            anyhow::bail!("Harga plan tidak boleh negatif.");
        }
        let now_str = Utc::now()
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();
        for (plan, price) in [("small", small), ("smallpro", smallpro)] {
            self.plan_prices_coll()
                .update_one(
                    doc! { "plan": plan },
                    doc! { "$set": { "plan": plan, "price": price, "updated_at": &now_str } },
                )
                .upsert(true)
                .await?;
        }
        Ok(PlanPrices {
            small,
            smallpro,
            updated_at: now_str,
        })
    }

    // ==================== ACTIVITIES & TRANSACTIONS ====================

    #[allow(clippy::too_many_arguments)]
    pub async fn record_seller_activity(
        &self,
        seller: &SellerRecord,
        command: &str,
        target_user_id: i64,
        target_username: &str,
        target_name: &str,
        plan: &str,
        months: i64,
        status: &str,
        note: &str,
    ) -> Result<SellerActivity> {
        let seq = self.next_sequence("activity_id").await?;
        let activity_id = format!("ACT-{seq:06}");
        let now_utc = Utc::now();
        let now_wib = now_utc.with_timezone(&Jakarta);
        let date_wib = now_wib.format("%Y-%m-%d").to_string();
        let time_wib = now_wib.format("%H:%M:%S").to_string();
        let created_ts = now_utc.timestamp();
        let cmd_str = if command.starts_with('/') {
            command.to_ascii_lowercase()
        } else {
            format!("/{}", command.to_ascii_lowercase())
        };
        let clean_tuname = target_username.trim().trim_start_matches('@').to_string();

        let rec = SellerActivity {
            activity_id: activity_id.clone(),
            seller_id: seller.seller_id.clone(),
            seller_name: seller.name.clone(),
            seller_telegram_id: seller.telegram_user_id,
            command: cmd_str.clone(),
            target_user_id,
            target_username: clean_tuname.clone(),
            target_name: target_name.trim().to_string(),
            plan: plan.to_ascii_lowercase(),
            months,
            date_wib: date_wib.clone(),
            time_wib: time_wib.clone(),
            created_ts,
            status: status.to_string(),
            note: note.to_string(),
        };

        self.seller_activities_coll()
            .insert_one(doc! {
                "activity_id": &rec.activity_id,
                "seller_id": &rec.seller_id,
                "seller_name": &rec.seller_name,
                "seller_telegram_id": rec.seller_telegram_id,
                "command": &rec.command,
                "target_user_id": rec.target_user_id,
                "target_username": &rec.target_username,
                "target_name": &rec.target_name,
                "plan": &rec.plan,
                "months": rec.months,
                "date_wib": &rec.date_wib,
                "time_wib": &rec.time_wib,
                "year": now_wib.year(),
                "month": now_wib.month() as i32,
                "created_ts": rec.created_ts,
                "status": &rec.status,
                "note": &rec.note,
            })
            .await?;

        Ok(rec)
    }

    /// Record a verified successful sale transaction using a unique `source_key` (`chat_id:msg_id`)
    /// so duplicate transactions are impossible. Snapshots the current plan price & updates seller totals atomically.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_seller_transaction(
        &self,
        source_key: &str,
        seller: &SellerRecord,
        command: &str,
        target_user_id: i64,
        target_username: &str,
        target_name: &str,
        plan: &str,
        months: i64,
        prev_date_end_ts: Option<i64>,
        had_prem_before: bool,
    ) -> Result<Option<SellerTransaction>> {
        // Deduplication check
        if self
            .seller_transactions_coll()
            .find_one(doc! { "source_key": source_key })
            .await?
            .is_some()
        {
            return Ok(None);
        }

        let prices = self.get_plan_prices().await?;
        let norm_plan = if crate::is_pro_plan(plan) {
            "smallpro"
        } else {
            "small"
        };
        let unit_price = if norm_plan == "smallpro" {
            prices.smallpro
        } else {
            prices.small
        };
        let total_price = calculate_sale_amount(unit_price, months);

        let seq = self.next_sequence("transaction_id").await?;
        let now_utc = Utc::now();
        let now_wib = now_utc.with_timezone(&Jakarta);
        let transaction_id = format!("TRX-{}-{seq:05}", now_wib.format("%Y%m%d"));
        let date_wib = now_wib.format("%Y-%m-%d").to_string();
        let time_wib = now_wib.format("%H:%M:%S").to_string();
        let created_ts = now_utc.timestamp();
        let year = now_wib.year();
        let month = now_wib.month();
        let cmd_str = if command.starts_with('/') {
            command.to_ascii_lowercase()
        } else {
            format!("/{}", command.to_ascii_lowercase())
        };
        let clean_tuname = target_username.trim().trim_start_matches('@').to_string();

        let tx = SellerTransaction {
            transaction_id: transaction_id.clone(),
            source_key: source_key.to_string(),
            seller_id: seller.seller_id.clone(),
            seller_name: seller.name.clone(),
            seller_telegram_id: seller.telegram_user_id,
            target_user_id,
            target_username: clean_tuname,
            target_name: target_name.trim().to_string(),
            plan: norm_plan.to_string(),
            command: cmd_str,
            months: months.clamp(1, 12),
            unit_price,
            price: total_price,
            date_wib,
            time_wib,
            year,
            month,
            created_ts,
            status: "Success".to_string(),
            settlement_id: String::new(),
            settlement_status: "Unpaid".to_string(),
            prev_date_end_ts,
            had_prem_before,
        };

        let mut ins_doc = doc! {
            "transaction_id": &tx.transaction_id,
            "source_key": &tx.source_key,
            "seller_id": &tx.seller_id,
            "seller_name": &tx.seller_name,
            "seller_telegram_id": tx.seller_telegram_id,
            "target_user_id": tx.target_user_id,
            "target_username": &tx.target_username,
            "target_name": &tx.target_name,
            "plan": &tx.plan,
            "command": &tx.command,
            "months": tx.months,
            "unit_price": tx.unit_price,
            "price": tx.price,
            "date_wib": &tx.date_wib,
            "time_wib": &tx.time_wib,
            "year": tx.year,
            "month": tx.month as i32,
            "created_ts": tx.created_ts,
            "status": &tx.status,
            "settlement_id": &tx.settlement_id,
            "settlement_status": &tx.settlement_status,
            "had_prem_before": tx.had_prem_before,
        };
        if let Some(prev_ts) = tx.prev_date_end_ts {
            ins_doc.insert("prev_date_end_ts", prev_ts);
        }

        let insert_res = self
            .seller_transactions_coll()
            .insert_one(ins_doc)
            .await;

        if insert_res.is_err() {
            // Duplicate `source_key` raced concurrently -> do not double-count!
            return Ok(None);
        }

        let _ = self
            .sellers_coll()
            .update_one(
                doc! { "seller_id": &tx.seller_id },
                doc! {
                    "$inc": {
                        "total_transactions": 1_i64,
                        "total_revenue": tx.price,
                    }
                },
            )
            .await;

        Ok(Some(tx))
    }

    /// Admin action: update a transaction status (`Success` / `Cancelled` / `Failed`) and recompute seller totals accurately.
    pub async fn update_transaction_status(&self, transaction_id: &str, new_status: &str) -> Result<bool> {
        let Some(existing) = self
            .seller_transactions_coll()
            .find_one(doc! { "transaction_id": transaction_id })
            .await?
        else {
            return Ok(false);
        };
        let seller_id = existing.get_str("seller_id").unwrap_or("").to_string();
        let norm_status = match new_status.to_ascii_lowercase().as_str() {
            "success" => "Success",
            "pending" => "Pending",
            "failed" => "Failed",
            _ => "Cancelled",
        };
        self.seller_transactions_coll()
            .update_one(
                doc! { "transaction_id": transaction_id },
                doc! { "$set": { "status": norm_status } },
            )
            .await?;
        if !seller_id.is_empty() {
            self.recompute_seller_totals(&seller_id).await?;
        }
        Ok(true)
    }

    async fn recompute_seller_totals(&self, seller_id: &str) -> Result<()> {
        let mut cursor = self
            .seller_transactions_coll()
            .find(doc! { "seller_id": seller_id, "status": "Success" })
            .await?;
        let mut count = 0_i64;
        let mut rev = 0_i64;
        let mut settled_paid = 0_i64;
        while let Some(d) = cursor.try_next().await? {
            let price = doc_i64(&d, "price");
            count += 1;
            rev += price;
            if d.get_str("settlement_status").unwrap_or("Unpaid") == "Settled" {
                settled_paid += price;
            }
        }
        self.sellers_coll()
            .update_one(
                doc! { "seller_id": seller_id },
                doc! {
                    "$set": {
                        "total_transactions": count,
                        "total_revenue": rev,
                        "paid_amount": settled_paid,
                    }
                },
            )
            .await?;
        Ok(())
    }

    // ==================== ROLLING CUT-OFF SETTLEMENTS ====================

    /// Create a Pending full-settlement request locking ONLY the currently `Unpaid` `Success` transactions.
    /// Any new sales after this click stay `Unpaid` for the next settlement period.
    pub async fn create_settlement_request(&self, seller_id: &str) -> Result<SellerSettlement> {
        let Some(seller) = self.get_seller_by_id(seller_id).await? else {
            anyhow::bail!("Seller tidak ditemukan.");
        };

        if self
            .seller_settlements_coll()
            .find_one(doc! { "seller_id": seller_id, "status": "Pending" })
            .await?
            .is_some()
        {
            anyhow::bail!("Masih ada pengajuan setoran yang menunggu konfirmasi Owner.");
        }

        let mut cursor = self
            .seller_transactions_coll()
            .find(doc! {
                "seller_id": seller_id,
                "status": "Success",
                "settlement_status": { "$nin": ["Pending", "Settled"] },
            })
            .with_options(FindOptions::builder().sort(doc! { "created_ts": 1 }).build())
            .await?;

        let mut tx_ids = Vec::new();
        let mut amount = 0_i64;
        let mut period_start: Option<String> = None;
        let mut period_end: Option<String> = None;

        while let Some(d) = cursor.try_next().await? {
            let tx = doc_transaction(&d);
            tx_ids.push(tx.transaction_id);
            amount += tx.price;
            if !tx.date_wib.is_empty() {
                period_start = Some(match period_start {
                    Some(cur) if cur <= tx.date_wib => cur,
                    _ => tx.date_wib.clone(),
                });
                period_end = Some(match period_end {
                    Some(cur) if cur >= tx.date_wib => cur,
                    _ => tx.date_wib.clone(),
                });
            }
        }

        if tx_ids.is_empty() || amount <= 0 {
            anyhow::bail!("Tidak ada tagihan transaksi yang belum disetor.");
        }

        let seq = self.next_sequence("settlement_id").await?;
        let settlement_id = format!("STL-{seq:04}");
        let now_utc = Utc::now();
        let now_wib = now_utc.with_timezone(&Jakarta);
        let requested_at = now_wib.format("%Y-%m-%d %H:%M:%S WIB").to_string();
        let created_ts = now_utc.timestamp();
        let today_wib = now_wib.format("%Y-%m-%d").to_string();

        let stl = SellerSettlement {
            settlement_id: settlement_id.clone(),
            seller_id: seller.seller_id.clone(),
            seller_name: seller.name.clone(),
            seller_telegram_id: seller.telegram_user_id,
            period_start: period_start.unwrap_or_else(|| today_wib.clone()),
            period_end: period_end.unwrap_or(today_wib),
            tx_count: tx_ids.len() as i64,
            tx_ids: tx_ids.clone(),
            amount,
            status: "Pending".to_string(),
            requested_at,
            confirmed_at: String::new(),
            created_ts,
        };

        self.seller_settlements_coll()
            .insert_one(doc! {
                "settlement_id": &stl.settlement_id,
                "seller_id": &stl.seller_id,
                "seller_name": &stl.seller_name,
                "seller_telegram_id": stl.seller_telegram_id,
                "period_start": &stl.period_start,
                "period_end": &stl.period_end,
                "tx_count": stl.tx_count,
                "tx_ids": &stl.tx_ids,
                "amount": stl.amount,
                "status": &stl.status,
                "requested_at": &stl.requested_at,
                "confirmed_at": &stl.confirmed_at,
                "created_ts": stl.created_ts,
            })
            .await?;

        self.seller_transactions_coll()
            .update_many(
                doc! { "transaction_id": { "$in": &stl.tx_ids } },
                doc! { "$set": { "settlement_status": "Pending", "settlement_id": &stl.settlement_id } },
            )
            .await?;

        Ok(stl)
    }

    /// Owner approves a Pending settlement: locks those transactions as `Settled` & updates seller `paid_amount`.
    pub async fn approve_settlement(&self, settlement_id: &str) -> Result<SellerSettlement> {
        let Some(existing) = self
            .seller_settlements_coll()
            .find_one(doc! { "settlement_id": settlement_id })
            .await?
        else {
            anyhow::bail!("Data setoran tidak ditemukan.");
        };
        let mut stl = doc_settlement(&existing);
        if stl.status != "Pending" {
            anyhow::bail!("Setoran {} sudah berstatus {}.", stl.settlement_id, stl.status);
        }

        let confirmed_at = Utc::now()
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();

        self.seller_settlements_coll()
            .update_one(
                doc! { "settlement_id": settlement_id },
                doc! { "$set": { "status": "Approved", "confirmed_at": &confirmed_at } },
            )
            .await?;

        if !stl.tx_ids.is_empty() {
            self.seller_transactions_coll()
                .update_many(
                    doc! { "transaction_id": { "$in": &stl.tx_ids } },
                    doc! { "$set": { "settlement_status": "Settled", "settlement_id": settlement_id } },
                )
                .await?;
        }

        self.recompute_seller_totals(&stl.seller_id).await?;
        stl.status = "Approved".to_string();
        stl.confirmed_at = confirmed_at;
        Ok(stl)
    }

    /// Owner rejects a Pending settlement: reverts those transactions back to `Unpaid`.
    pub async fn reject_settlement(&self, settlement_id: &str) -> Result<SellerSettlement> {
        let Some(existing) = self
            .seller_settlements_coll()
            .find_one(doc! { "settlement_id": settlement_id })
            .await?
        else {
            anyhow::bail!("Data setoran tidak ditemukan.");
        };
        let mut stl = doc_settlement(&existing);
        if stl.status != "Pending" {
            anyhow::bail!("Setoran {} sudah berstatus {}.", stl.settlement_id, stl.status);
        }

        let confirmed_at = Utc::now()
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();

        self.seller_settlements_coll()
            .update_one(
                doc! { "settlement_id": settlement_id },
                doc! { "$set": { "status": "Rejected", "confirmed_at": &confirmed_at } },
            )
            .await?;

        if !stl.tx_ids.is_empty() {
            self.seller_transactions_coll()
                .update_many(
                    doc! { "transaction_id": { "$in": &stl.tx_ids } },
                    doc! { "$set": { "settlement_status": "Unpaid", "settlement_id": "" } },
                )
                .await?;
        }

        self.recompute_seller_totals(&stl.seller_id).await?;
        stl.status = "Rejected".to_string();
        stl.confirmed_at = confirmed_at;
        Ok(stl)
    }

    // ==================== CANCEL / DURATION ADJUSTMENTS ====================

    pub async fn get_transaction_by_id(&self, transaction_id: &str) -> Result<Option<SellerTransaction>> {
        let found = self
            .seller_transactions_coll()
            .find_one(doc! { "transaction_id": transaction_id })
            .await?;
        Ok(found.map(|d| doc_transaction(&d)))
    }

    /// Create a Pending cancel or duration-change request for Owner 1-click approval.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_adjustment_request(
        &self,
        transaction_id: &str,
        kind: &str,
        new_months: i64,
        reason: &str,
        origin_chat_id: i64,
        origin_message_id: i64,
    ) -> Result<SellerAdjustment> {
        let Some(tx) = self.get_transaction_by_id(transaction_id).await? else {
            anyhow::bail!("Transaksi tidak ditemukan.");
        };
        if tx.status != "Success" {
            anyhow::bail!("Transaksi {} sudah berstatus {}.", tx.transaction_id, tx.status);
        }
        if !(tx.settlement_status.is_empty() || tx.settlement_status == "Unpaid") {
            anyhow::bail!(
                "Transaksi {} sudah masuk setoran ({}) sehingga tidak bisa diajukan koreksi.",
                tx.transaction_id,
                tx.settlement_status
            );
        }
        if self
            .seller_adjustments_coll()
            .find_one(doc! { "transaction_id": transaction_id, "status": "Pending" })
            .await?
            .is_some()
        {
            anyhow::bail!("Sudah ada pengajuan koreksi yang menunggu konfirmasi Owner untuk transaksi ini.");
        }

        let norm_kind = if kind.eq_ignore_ascii_case("change_months") {
            "change_months"
        } else {
            "cancel"
        };
        let (final_months, final_price) = if norm_kind == "change_months" {
            if !(1..=12).contains(&new_months) {
                anyhow::bail!("Durasi bulan harus antara 1 sampai 12.");
            }
            if new_months == tx.months {
                anyhow::bail!("Durasi baru sama dengan durasi saat ini ({new_months} bulan).");
            }
            (new_months, calculate_sale_amount(tx.unit_price, new_months))
        } else {
            (0, 0)
        };

        let seq = self.next_sequence("adjustment_id").await?;
        let adjustment_id = format!("ADJ-{seq:04}");
        let now_utc = Utc::now();
        let now_wib = now_utc.with_timezone(&Jakarta);
        let requested_at = now_wib.format("%Y-%m-%d %H:%M:%S WIB").to_string();

        let adj = SellerAdjustment {
            adjustment_id: adjustment_id.clone(),
            transaction_id: tx.transaction_id,
            seller_id: tx.seller_id,
            seller_name: tx.seller_name,
            seller_telegram_id: tx.seller_telegram_id,
            target_user_id: tx.target_user_id,
            target_username: tx.target_username,
            plan: tx.plan,
            kind: norm_kind.to_string(),
            old_months: tx.months,
            new_months: final_months,
            old_price: tx.price,
            new_price: final_price,
            reason: reason.trim().to_string(),
            status: "Pending".to_string(),
            requested_at,
            resolved_at: String::new(),
            created_ts: now_utc.timestamp(),
            origin_chat_id,
            origin_message_id,
        };

        self.seller_adjustments_coll()
            .insert_one(doc! {
                "adjustment_id": &adj.adjustment_id,
                "transaction_id": &adj.transaction_id,
                "seller_id": &adj.seller_id,
                "seller_name": &adj.seller_name,
                "seller_telegram_id": adj.seller_telegram_id,
                "target_user_id": adj.target_user_id,
                "target_username": &adj.target_username,
                "plan": &adj.plan,
                "kind": &adj.kind,
                "old_months": adj.old_months,
                "new_months": adj.new_months,
                "old_price": adj.old_price,
                "new_price": adj.new_price,
                "reason": &adj.reason,
                "status": &adj.status,
                "requested_at": &adj.requested_at,
                "resolved_at": &adj.resolved_at,
                "created_ts": adj.created_ts,
                "origin_chat_id": adj.origin_chat_id,
                "origin_message_id": adj.origin_message_id,
            })
            .await?;

        Ok(adj)
    }

    /// Audit log entry for instant Auto-Undo (within 10 mins, buyer not logged in).
    pub async fn record_auto_undo_adjustment(
        &self,
        tx: &SellerTransaction,
        reason: &str,
    ) -> Result<SellerAdjustment> {
        let seq = self.next_sequence("adjustment_id").await?;
        let adjustment_id = format!("ADJ-{seq:04}");
        let now_utc = Utc::now();
        let now_str = now_utc
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();

        let adj = SellerAdjustment {
            adjustment_id,
            transaction_id: tx.transaction_id.clone(),
            seller_id: tx.seller_id.clone(),
            seller_name: tx.seller_name.clone(),
            seller_telegram_id: tx.seller_telegram_id,
            target_user_id: tx.target_user_id,
            target_username: tx.target_username.clone(),
            plan: tx.plan.clone(),
            kind: "cancel".to_string(),
            old_months: tx.months,
            new_months: 0,
            old_price: tx.price,
            new_price: 0,
            reason: reason.trim().to_string(),
            status: "AutoUndone".to_string(),
            requested_at: now_str.clone(),
            resolved_at: now_str,
            created_ts: now_utc.timestamp(),
            origin_chat_id: 0,
            origin_message_id: 0,
        };

        self.seller_adjustments_coll()
            .insert_one(doc! {
                "adjustment_id": &adj.adjustment_id,
                "transaction_id": &adj.transaction_id,
                "seller_id": &adj.seller_id,
                "seller_name": &adj.seller_name,
                "seller_telegram_id": adj.seller_telegram_id,
                "target_user_id": adj.target_user_id,
                "target_username": &adj.target_username,
                "plan": &adj.plan,
                "kind": &adj.kind,
                "old_months": adj.old_months,
                "new_months": adj.new_months,
                "old_price": adj.old_price,
                "new_price": adj.new_price,
                "reason": &adj.reason,
                "status": &adj.status,
                "requested_at": &adj.requested_at,
                "resolved_at": &adj.resolved_at,
                "created_ts": adj.created_ts,
                "origin_chat_id": 0_i64,
                "origin_message_id": 0_i64,
            })
            .await?;

        Ok(adj)
    }

    /// Audit log entry for instant duration increase (`new_months > old_months`) applied without Owner approval.
    pub async fn record_auto_upgrade_adjustment(
        &self,
        tx: &SellerTransaction,
        old_months: i64,
        old_price: i64,
    ) -> Result<SellerAdjustment> {
        let seq = self.next_sequence("adjustment_id").await?;
        let adjustment_id = format!("ADJ-{seq:04}");
        let now_utc = Utc::now();
        let now_str = now_utc
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();

        let adj = SellerAdjustment {
            adjustment_id,
            transaction_id: tx.transaction_id.clone(),
            seller_id: tx.seller_id.clone(),
            seller_name: tx.seller_name.clone(),
            seller_telegram_id: tx.seller_telegram_id,
            target_user_id: tx.target_user_id,
            target_username: tx.target_username.clone(),
            plan: tx.plan.clone(),
            kind: "change_months".to_string(),
            old_months,
            new_months: tx.months,
            old_price,
            new_price: tx.price,
            reason: format!("Tambah durasi langsung {} -> {} bulan", old_months, tx.months),
            status: "AutoUpgraded".to_string(),
            requested_at: now_str.clone(),
            resolved_at: now_str,
            created_ts: now_utc.timestamp(),
            origin_chat_id: 0,
            origin_message_id: 0,
        };

        self.seller_adjustments_coll()
            .insert_one(doc! {
                "adjustment_id": &adj.adjustment_id,
                "transaction_id": &adj.transaction_id,
                "seller_id": &adj.seller_id,
                "seller_name": &adj.seller_name,
                "seller_telegram_id": adj.seller_telegram_id,
                "target_user_id": adj.target_user_id,
                "target_username": &adj.target_username,
                "plan": &adj.plan,
                "kind": &adj.kind,
                "old_months": adj.old_months,
                "new_months": adj.new_months,
                "old_price": adj.old_price,
                "new_price": adj.new_price,
                "reason": &adj.reason,
                "status": &adj.status,
                "requested_at": &adj.requested_at,
                "resolved_at": &adj.resolved_at,
                "created_ts": adj.created_ts,
                "origin_chat_id": 0_i64,
                "origin_message_id": 0_i64,
            })
            .await?;

        Ok(adj)
    }

    /// Cancel a transaction in DB & recompute seller totals. Caller performs userbot/expiry rollback.
    pub async fn apply_transaction_cancel_db(&self, transaction_id: &str) -> Result<SellerTransaction> {
        let Some(mut tx) = self.get_transaction_by_id(transaction_id).await? else {
            anyhow::bail!("Transaksi tidak ditemukan.");
        };
        if tx.status == "Cancelled" {
            anyhow::bail!("Transaksi {} sudah dibatalkan sebelumnya.", tx.transaction_id);
        }
        self.seller_transactions_coll()
            .update_one(
                doc! { "transaction_id": transaction_id },
                doc! { "$set": { "status": "Cancelled", "settlement_status": "Unpaid", "settlement_id": "" } },
            )
            .await?;
        self.recompute_seller_totals(&tx.seller_id).await?;
        tx.status = "Cancelled".to_string();
        tx.settlement_status = "Unpaid".to_string();
        tx.settlement_id = String::new();
        Ok(tx)
    }

    /// Change a transaction's `months` & `price` (keeping its original `unit_price` snapshot) & recompute seller totals.
    /// Returns `(updated_tx, delta_months)` where `delta_months = new_months - old_months`.
    pub async fn apply_transaction_months_change_db(
        &self,
        transaction_id: &str,
        new_months: i64,
    ) -> Result<(SellerTransaction, i64)> {
        if !(1..=12).contains(&new_months) {
            anyhow::bail!("Durasi bulan harus antara 1 hingga 12.");
        }
        let Some(mut tx) = self.get_transaction_by_id(transaction_id).await? else {
            anyhow::bail!("Transaksi tidak ditemukan.");
        };
        if tx.status != "Success" {
            anyhow::bail!("Hanya transaksi berstatus Success yang dapat diubah durasinya.");
        }
        let delta_months = new_months - tx.months;
        let new_price = calculate_sale_amount(tx.unit_price, new_months);
        self.seller_transactions_coll()
            .update_one(
                doc! { "transaction_id": transaction_id },
                doc! { "$set": { "months": new_months, "price": new_price } },
            )
            .await?;
        self.recompute_seller_totals(&tx.seller_id).await?;
        tx.months = new_months;
        tx.price = new_price;
        Ok((tx, delta_months))
    }

    pub async fn get_adjustment_by_id(&self, adjustment_id: &str) -> Result<Option<SellerAdjustment>> {
        let found = self
            .seller_adjustments_coll()
            .find_one(doc! { "adjustment_id": adjustment_id })
            .await?;
        Ok(found.map(|d| doc_adjustment(&d)))
    }

    pub async fn resolve_adjustment_status(
        &self,
        adjustment_id: &str,
        new_status: &str,
    ) -> Result<SellerAdjustment> {
        let Some(mut adj) = self.get_adjustment_by_id(adjustment_id).await? else {
            anyhow::bail!("Pengajuan koreksi tidak ditemukan.");
        };
        if adj.status != "Pending" {
            anyhow::bail!("Pengajuan {} sudah berstatus {}.", adj.adjustment_id, adj.status);
        }
        let resolved_at = Utc::now()
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();
        self.seller_adjustments_coll()
            .update_one(
                doc! { "adjustment_id": adjustment_id },
                doc! { "$set": { "status": new_status, "resolved_at": &resolved_at } },
            )
            .await?;
        adj.status = new_status.to_string();
        adj.resolved_at = resolved_at;
        Ok(adj)
    }

    pub async fn list_adjustments(
        &self,
        status: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SellerAdjustment>> {
        let mut filter = doc! {};
        if let Some(st) = status.filter(|s| !s.trim().is_empty() && *s != "all") {
            filter.insert("status", st.trim());
        }
        let opts = FindOptions::builder()
            .sort(doc! { "created_ts": -1 })
            .limit(limit.clamp(1, 300))
            .build();
        let mut cursor = self
            .seller_adjustments_coll()
            .find(filter)
            .with_options(opts)
            .await?;
        let mut out = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            out.push(doc_adjustment(&d));
        }
        Ok(out)
    }

    // ==================== ACCOUNT TRANSFERS (BANNED / SWITCH ACCOUNT) ====================

    #[allow(clippy::too_many_arguments)]
    pub async fn create_account_transfer_request(
        &self,
        requester_id: i64,
        requester_name: &str,
        seller_id: &str,
        old_user_id: i64,
        new_user_id: i64,
        new_username: &str,
        plan: &str,
        remaining_secs: i64,
        old_status_note: &str,
        initial_status: &str,
        origin_chat_id: i64,
        origin_message_id: i64,
    ) -> Result<AccountTransferRequest> {
        if old_user_id == new_user_id {
            anyhow::bail!("User ID lama dan User ID baru tidak boleh sama.");
        }
        if remaining_secs <= 0 {
            anyhow::bail!("Akun lama tidak memiliki sisa masa aktif untuk dipindahkan.");
        }
        if initial_status == "Pending"
            && self
                .account_transfers_coll()
                .find_one(doc! { "old_user_id": old_user_id, "status": "Pending" })
                .await?
                .is_some()
        {
            anyhow::bail!("Sudah ada pengajuan pindah akun yang menunggu konfirmasi Owner untuk User ID {old_user_id}.");
        }

        let seq = self.next_sequence("transfer_id").await?;
        let transfer_id = format!("TRF-{seq:04}");
        let now_utc = Utc::now();
        let now_str = now_utc
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();
        let resolved_at = if initial_status == "Pending" {
            String::new()
        } else {
            now_str.clone()
        };

        let trf = AccountTransferRequest {
            transfer_id,
            requester_id,
            requester_name: requester_name.trim().to_string(),
            seller_id: seller_id.trim().to_string(),
            old_user_id,
            new_user_id,
            new_username: new_username.trim().trim_start_matches('@').to_string(),
            plan: plan.to_ascii_lowercase(),
            remaining_secs,
            old_status_note: old_status_note.to_string(),
            status: initial_status.to_string(),
            requested_at: now_str,
            resolved_at,
            created_ts: now_utc.timestamp(),
            origin_chat_id,
            origin_message_id,
        };

        self.account_transfers_coll()
            .insert_one(doc! {
                "transfer_id": &trf.transfer_id,
                "requester_id": trf.requester_id,
                "requester_name": &trf.requester_name,
                "seller_id": &trf.seller_id,
                "old_user_id": trf.old_user_id,
                "new_user_id": trf.new_user_id,
                "new_username": &trf.new_username,
                "plan": &trf.plan,
                "remaining_secs": trf.remaining_secs,
                "old_status_note": &trf.old_status_note,
                "status": &trf.status,
                "requested_at": &trf.requested_at,
                "resolved_at": &trf.resolved_at,
                "created_ts": trf.created_ts,
                "origin_chat_id": trf.origin_chat_id,
                "origin_message_id": trf.origin_message_id,
            })
            .await?;

        Ok(trf)
    }

    pub async fn get_account_transfer_by_id(
        &self,
        transfer_id: &str,
    ) -> Result<Option<AccountTransferRequest>> {
        let found = self
            .account_transfers_coll()
            .find_one(doc! { "transfer_id": transfer_id })
            .await?;
        Ok(found.map(|d| doc_transfer(&d)))
    }

    pub async fn resolve_account_transfer_status(
        &self,
        transfer_id: &str,
        new_status: &str,
    ) -> Result<AccountTransferRequest> {
        let Some(mut trf) = self.get_account_transfer_by_id(transfer_id).await? else {
            anyhow::bail!("Pengajuan pindah akun tidak ditemukan.");
        };
        if trf.status != "Pending" {
            anyhow::bail!("Pengajuan {} sudah berstatus {}.", trf.transfer_id, trf.status);
        }
        let resolved_at = Utc::now()
            .with_timezone(&Jakarta)
            .format("%Y-%m-%d %H:%M:%S WIB")
            .to_string();
        self.account_transfers_coll()
            .update_one(
                doc! { "transfer_id": transfer_id },
                doc! { "$set": { "status": new_status, "resolved_at": &resolved_at } },
            )
            .await?;
        trf.status = new_status.to_string();
        trf.resolved_at = resolved_at;
        Ok(trf)
    }

    pub async fn list_account_transfers(
        &self,
        status: Option<&str>,
        limit: i64,
    ) -> Result<Vec<AccountTransferRequest>> {
        let mut filter = doc! {};
        if let Some(st) = status.filter(|s| !s.trim().is_empty() && *s != "all") {
            filter.insert("status", st.trim());
        }
        let opts = FindOptions::builder()
            .sort(doc! { "created_ts": -1 })
            .limit(limit.clamp(1, 200))
            .build();
        let mut cursor = self
            .account_transfers_coll()
            .find(filter)
            .with_options(opts)
            .await?;
        let mut out = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            out.push(doc_transfer(&d));
        }
        Ok(out)
    }

    /// Owner-only full reset of all seller & sales collections back to 0 (fresh IDs SLR-0001 / STL-0001).
    /// Strictly preserves `plan_prices`, userbots/clients, prem access, and buyer expiry dates.
    pub async fn reset_all_sales_data(&self) -> Result<()> {
        self.sellers_coll().delete_many(doc! {}).await?;
        self.seller_activities_coll().delete_many(doc! {}).await?;
        self.seller_transactions_coll().delete_many(doc! {}).await?;
        self.seller_settlements_coll().delete_many(doc! {}).await?;
        self.seller_adjustments_coll().delete_many(doc! {}).await?;
        self.sales_counters_coll()
            .delete_many(doc! {
                "_id": {
                    "$in": [
                        "seller_id",
                        "activity_id",
                        "transaction_id",
                        "settlement_id",
                        "adjustment_id"
                    ]
                }
            })
            .await?;
        Ok(())
    }

    /// Owner 1-click "Tandai Lunas Semua" from Admin Portal:
    /// settles all non-settled `Success` transactions into a clean Approved `STL-XXXX` period record.
    pub async fn settle_all_unpaid_direct(&self, seller_id: &str) -> Result<SellerSettlement> {
        let Some(seller) = self.get_seller_by_id(seller_id).await? else {
            anyhow::bail!("Seller tidak ditemukan.");
        };

        let mut cursor = self
            .seller_transactions_coll()
            .find(doc! {
                "seller_id": seller_id,
                "status": "Success",
                "settlement_status": { "$ne": "Settled" },
            })
            .with_options(FindOptions::builder().sort(doc! { "created_ts": 1 }).build())
            .await?;

        let mut tx_ids = Vec::new();
        let mut amount = 0_i64;
        let mut period_start: Option<String> = None;
        let mut period_end: Option<String> = None;

        while let Some(d) = cursor.try_next().await? {
            let tx = doc_transaction(&d);
            tx_ids.push(tx.transaction_id);
            amount += tx.price;
            if !tx.date_wib.is_empty() {
                period_start = Some(match period_start {
                    Some(cur) if cur <= tx.date_wib => cur,
                    _ => tx.date_wib.clone(),
                });
                period_end = Some(match period_end {
                    Some(cur) if cur >= tx.date_wib => cur,
                    _ => tx.date_wib.clone(),
                });
            }
        }

        if tx_ids.is_empty() || amount <= 0 {
            anyhow::bail!("Semua transaksi seller ini sudah lunas.");
        }

        let now_utc = Utc::now();
        let now_wib = now_utc.with_timezone(&Jakarta);
        let now_str = now_wib.format("%Y-%m-%d %H:%M:%S WIB").to_string();
        let today_wib = now_wib.format("%Y-%m-%d").to_string();
        let p_start = period_start.unwrap_or_else(|| today_wib.clone());
        let p_end = period_end.unwrap_or(today_wib);

        // If seller already has a Pending settlement, reuse and upgrade it cleanly to Approved covering all unsettled txs
        if let Some(pending_doc) = self
            .seller_settlements_coll()
            .find_one(doc! { "seller_id": seller_id, "status": "Pending" })
            .await?
        {
            let mut stl = doc_settlement(&pending_doc);
            stl.period_start = p_start;
            stl.period_end = p_end;
            stl.tx_count = tx_ids.len() as i64;
            stl.tx_ids = tx_ids.clone();
            stl.amount = amount;
            stl.status = "Approved".to_string();
            stl.confirmed_at = now_str.clone();

            self.seller_settlements_coll()
                .update_one(
                    doc! { "settlement_id": &stl.settlement_id },
                    doc! {
                        "$set": {
                            "period_start": &stl.period_start,
                            "period_end": &stl.period_end,
                            "tx_count": stl.tx_count,
                            "tx_ids": &stl.tx_ids,
                            "amount": stl.amount,
                            "status": "Approved",
                            "confirmed_at": &stl.confirmed_at,
                        }
                    },
                )
                .await?;

            self.seller_transactions_coll()
                .update_many(
                    doc! { "transaction_id": { "$in": &stl.tx_ids } },
                    doc! { "$set": { "settlement_status": "Settled", "settlement_id": &stl.settlement_id } },
                )
                .await?;

            self.recompute_seller_totals(seller_id).await?;
            return Ok(stl);
        }

        let seq = self.next_sequence("settlement_id").await?;
        let settlement_id = format!("STL-{seq:04}");
        let stl = SellerSettlement {
            settlement_id: settlement_id.clone(),
            seller_id: seller.seller_id.clone(),
            seller_name: seller.name.clone(),
            seller_telegram_id: seller.telegram_user_id,
            period_start: p_start,
            period_end: p_end,
            tx_count: tx_ids.len() as i64,
            tx_ids: tx_ids.clone(),
            amount,
            status: "Approved".to_string(),
            requested_at: now_str.clone(),
            confirmed_at: now_str,
            created_ts: now_utc.timestamp(),
        };

        self.seller_settlements_coll()
            .insert_one(doc! {
                "settlement_id": &stl.settlement_id,
                "seller_id": &stl.seller_id,
                "seller_name": &stl.seller_name,
                "seller_telegram_id": stl.seller_telegram_id,
                "period_start": &stl.period_start,
                "period_end": &stl.period_end,
                "tx_count": stl.tx_count,
                "tx_ids": &stl.tx_ids,
                "amount": stl.amount,
                "status": &stl.status,
                "requested_at": &stl.requested_at,
                "confirmed_at": &stl.confirmed_at,
                "created_ts": stl.created_ts,
            })
            .await?;

        self.seller_transactions_coll()
            .update_many(
                doc! { "transaction_id": { "$in": &stl.tx_ids } },
                doc! { "$set": { "settlement_status": "Settled", "settlement_id": &stl.settlement_id } },
            )
            .await?;

        self.recompute_seller_totals(seller_id).await?;
        Ok(stl)
    }

    pub async fn list_settlements(
        &self,
        seller_id: Option<&str>,
        status: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SellerSettlement>> {
        let mut filter = doc! {};
        if let Some(sid) = seller_id.filter(|s| !s.trim().is_empty() && *s != "all") {
            filter.insert("seller_id", sid.trim());
        }
        if let Some(st) = status.filter(|s| !s.trim().is_empty() && *s != "all") {
            filter.insert("status", st.trim());
        }
        let opts = FindOptions::builder()
            .sort(doc! { "created_ts": -1 })
            .limit(limit.clamp(1, 500))
            .build();
        let mut cursor = self
            .seller_settlements_coll()
            .find(filter)
            .with_options(opts)
            .await?;
        let mut out = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            out.push(doc_settlement(&d));
        }
        Ok(out)
    }

    // ==================== LISTING & FILTERING ====================

    #[allow(clippy::too_many_arguments)]
    pub async fn list_sellers(
        &self,
        search: Option<&str>,
        status: Option<&str>,
        date_from: Option<&str>,
        date_to: Option<&str>,
        sort_by: Option<&str>,
        page: usize,
        per_page: usize,
    ) -> Result<(Vec<SellerRecord>, usize)> {
        let mut cursor = self.sellers_coll().find(doc! {}).await?;
        let mut all = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            all.push(doc_seller(&d));
        }

        let (ts_from, ts_to) = parse_wib_date_bounds(date_from, date_to);
        let q = search.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let st = status.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty() && s != "all");

        let mut filtered: Vec<SellerRecord> = all
            .into_iter()
            .filter(|s| {
                if let Some(ref st_val) = st {
                    if s.status.to_ascii_lowercase() != *st_val {
                        return false;
                    }
                }
                if let Some(f) = ts_from {
                    if s.registered_ts < f {
                        return false;
                    }
                }
                if let Some(t) = ts_to {
                    if s.registered_ts > t {
                        return false;
                    }
                }
                if let Some(ref needle) = q {
                    let hit = s.seller_id.to_ascii_lowercase().contains(needle)
                        || s.name.to_ascii_lowercase().contains(needle)
                        || s.username.to_ascii_lowercase().contains(needle)
                        || s.telegram_user_id.to_string().contains(needle);
                    if !hit {
                        return false;
                    }
                }
                true
            })
            .collect();

        match sort_by.unwrap_or("revenue") {
            "transactions" => filtered.sort_by(|a, b| {
                b.total_transactions
                    .cmp(&a.total_transactions)
                    .then_with(|| b.total_revenue.cmp(&a.total_revenue))
            }),
            "newest" => filtered.sort_by(|a, b| b.registered_ts.cmp(&a.registered_ts)),
            "due" => filtered.sort_by(|a, b| b.amount_due.cmp(&a.amount_due)),
            _ => filtered.sort_by(|a, b| {
                b.total_revenue
                    .cmp(&a.total_revenue)
                    .then_with(|| b.total_transactions.cmp(&a.total_transactions))
            }),
        }

        let total = filtered.len();
        let per = per_page.clamp(1, 200);
        let start = page.saturating_sub(1) * per;
        let items = filtered.into_iter().skip(start).take(per).collect();
        Ok((items, total))
    }

    pub async fn list_activities(
        &self,
        seller_id: Option<&str>,
        command: Option<&str>,
        status: Option<&str>,
        date_from: Option<&str>,
        date_to: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SellerActivity>> {
        let mut filter = doc! {};
        if let Some(sid) = seller_id.filter(|s| !s.trim().is_empty() && *s != "all") {
            filter.insert("seller_id", sid.trim());
        }
        if let Some(cmd) = command.filter(|s| !s.trim().is_empty() && *s != "all") {
            let norm = if cmd.starts_with('/') {
                cmd.to_ascii_lowercase()
            } else {
                format!("/{}", cmd.to_ascii_lowercase())
            };
            filter.insert("command", norm);
        }
        if let Some(st) = status.filter(|s| !s.trim().is_empty() && *s != "all") {
            filter.insert("status", st.trim());
        }
        let (ts_from, ts_to) = parse_wib_date_bounds(date_from, date_to);
        if ts_from.is_some() || ts_to.is_some() {
            let mut rng = doc! {};
            if let Some(f) = ts_from {
                rng.insert("$gte", f);
            }
            if let Some(t) = ts_to {
                rng.insert("$lte", t);
            }
            filter.insert("created_ts", rng);
        }

        let opts = FindOptions::builder()
            .sort(doc! { "created_ts": -1 })
            .limit(limit.clamp(1, 2000))
            .build();
        let mut cursor = self.seller_activities_coll().find(filter).with_options(opts).await?;
        let mut out = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            out.push(doc_activity(&d));
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_transactions(
        &self,
        seller_id: Option<&str>,
        year: Option<i32>,
        month: Option<u32>,
        status: Option<&str>,
        date_from: Option<&str>,
        date_to: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SellerTransaction>> {
        let mut filter = doc! {};
        if let Some(sid) = seller_id.filter(|s| !s.trim().is_empty() && *s != "all") {
            filter.insert("seller_id", sid.trim());
        }
        if let Some(y) = year {
            filter.insert("year", y);
        }
        if let Some(m) = month {
            filter.insert("month", m as i32);
        }
        if let Some(st) = status.filter(|s| !s.trim().is_empty() && *s != "all") {
            filter.insert("status", st.trim());
        }
        let (ts_from, ts_to) = parse_wib_date_bounds(date_from, date_to);
        if ts_from.is_some() || ts_to.is_some() {
            let mut rng = doc! {};
            if let Some(f) = ts_from {
                rng.insert("$gte", f);
            }
            if let Some(t) = ts_to {
                rng.insert("$lte", t);
            }
            filter.insert("created_ts", rng);
        }

        let opts = FindOptions::builder()
            .sort(doc! { "created_ts": -1 })
            .limit(limit.clamp(1, 5000))
            .build();
        let mut cursor = self
            .seller_transactions_coll()
            .find(filter)
            .with_options(opts)
            .await?;
        let mut out = Vec::new();
        while let Some(d) = cursor.try_next().await? {
            out.push(doc_transaction(&d));
        }
        Ok(out)
    }

    // ==================== ANALYTICS & REPORTS ====================

    pub async fn get_sales_overview(&self) -> Result<SalesOverviewStats> {
        let (sellers, _) = self.list_sellers(None, None, None, None, Some("revenue"), 1, 200).await?;
        let total_sellers = sellers.len() as i64;
        let active_sellers = sellers.iter().filter(|s| s.status == "Active").count() as i64;

        let now_wib = Utc::now().with_timezone(&Jakarta);
        let today_str = now_wib.format("%Y-%m-%d").to_string();
        let cur_year = now_wib.year();
        let cur_month = now_wib.month();

        let mut tx_cursor = self
            .seller_transactions_coll()
            .find(doc! { "status": "Success" })
            .await?;

        let mut total_transactions = 0_i64;
        let mut total_revenue = 0_i64;
        let mut today_revenue = 0_i64;
        let mut month_revenue = 0_i64;
        let mut month_transactions = 0_i64;
        let mut small_sold = 0_i64;
        let mut smallpro_sold = 0_i64;
        let mut small_revenue = 0_i64;
        let mut smallpro_revenue = 0_i64;

        let mut daily_map: HashMap<String, (i64, i64)> = HashMap::new();
        let mut monthly_map: HashMap<u32, (i64, i64, i64, i64)> = HashMap::new();
        let mut seller_plan_map: HashMap<String, (i64, i64, i64, i64)> = HashMap::new();

        while let Some(d) = tx_cursor.try_next().await? {
            let tx = doc_transaction(&d);
            total_transactions += 1;
            total_revenue += tx.price;

            if tx.date_wib == today_str {
                today_revenue += tx.price;
            }
            if tx.year == cur_year && tx.month == cur_month {
                month_revenue += tx.price;
                month_transactions += 1;
            }
            let is_pro = crate::is_pro_plan(&tx.plan);
            if is_pro {
                smallpro_sold += 1;
                smallpro_revenue += tx.price;
            } else {
                small_sold += 1;
                small_revenue += tx.price;
            }

            let d_ent = daily_map.entry(tx.date_wib.clone()).or_insert((0, 0));
            d_ent.0 += tx.price;
            d_ent.1 += 1;

            if tx.year == cur_year {
                let m_ent = monthly_map.entry(tx.month).or_insert((0, 0, 0, 0));
                m_ent.0 += tx.price;
                m_ent.1 += 1;
                if is_pro {
                    m_ent.3 += 1;
                } else {
                    m_ent.2 += 1;
                }
            }

            let s_ent = seller_plan_map.entry(tx.seller_id.clone()).or_insert((0, 0, 0, 0));
            s_ent.0 += tx.price;
            s_ent.1 += 1;
            if is_pro {
                s_ent.3 += 1;
            } else {
                s_ent.2 += 1;
            }
        }

        // Last 14 days WIB daily series
        let mut daily_series = Vec::with_capacity(14);
        for offset in (0..14).rev() {
            let day = (now_wib - Duration::days(offset)).format("%Y-%m-%d").to_string();
            let (rev, cnt) = daily_map.get(&day).copied().unwrap_or((0, 0));
            daily_series.push(DailyRevenuePoint {
                date: day,
                revenue: rev,
                transactions: cnt,
            });
        }

        let mut monthly_series = Vec::with_capacity(12);
        for m in 1..=12 {
            let (rev, cnt, sm, pr) = monthly_map.get(&m).copied().unwrap_or((0, 0, 0, 0));
            monthly_series.push(MonthlyPoint {
                month: m,
                label: month_name_id(m).to_string(),
                revenue: rev,
                transactions: cnt,
                failed: 0,
                small_sold: sm,
                smallpro_sold: pr,
            });
        }

        let mut seller_performance: Vec<SellerRankingRow> = sellers
            .iter()
            .map(|s| {
                let (rev, cnt, sm, pr) = seller_plan_map
                    .get(&s.seller_id)
                    .copied()
                    .unwrap_or((s.total_revenue, s.total_transactions, 0, 0));
                SellerRankingRow {
                    rank: 0,
                    seller_id: s.seller_id.clone(),
                    seller_name: s.name.clone(),
                    username: s.username.clone(),
                    telegram_user_id: s.telegram_user_id,
                    total_transactions: cnt,
                    small_sold: sm,
                    smallpro_sold: pr,
                    total_revenue: rev,
                }
            })
            .collect();
        seller_performance.sort_by(|a, b| {
            b.total_revenue
                .cmp(&a.total_revenue)
                .then_with(|| b.total_transactions.cmp(&a.total_transactions))
        });
        for (idx, row) in seller_performance.iter_mut().enumerate() {
            row.rank = idx + 1;
        }

        let (top_seller_name, top_seller_id, top_seller_revenue) = seller_performance
            .first()
            .filter(|r| r.total_revenue > 0)
            .map(|r| (r.seller_name.clone(), r.seller_id.clone(), r.total_revenue))
            .unwrap_or_else(|| ("-".to_string(), "-".to_string(), 0));

        Ok(SalesOverviewStats {
            total_sellers,
            active_sellers,
            total_transactions,
            total_revenue,
            today_revenue,
            month_revenue,
            month_transactions,
            top_seller_name,
            top_seller_id,
            top_seller_revenue,
            small_sold,
            smallpro_sold,
            small_revenue,
            smallpro_revenue,
            daily_series,
            monthly_series,
            seller_performance: seller_performance.into_iter().take(15).collect(),
        })
    }

    /// Complete January–December monthly sales report + rankings + MoM/YoY comparisons + transaction details.
    pub async fn get_monthly_sales_report(&self, year: i32, month: u32) -> Result<MonthlySalesReport> {
        let month = month.clamp(1, 12);
        let (sellers, _) = self.list_sellers(None, None, None, None, None, 1, 200).await?;
        let seller_lookup: HashMap<String, &SellerRecord> =
            sellers.iter().map(|s| (s.seller_id.clone(), s)).collect();

        // Fetch all transactions for `year` AND previous year (for YoY + Jan vs Dec MoM comparison)
        let mut cursor = self
            .seller_transactions_coll()
            .find(doc! { "year": { "$in": [year, year - 1] } })
            .with_options(FindOptions::builder().sort(doc! { "created_ts": -1 }).build())
            .await?;

        let mut yearly_buckets: [MonthlyPoint; 12] = std::array::from_fn(|i| MonthlyPoint {
            month: (i + 1) as u32,
            label: month_name_id((i + 1) as u32).to_string(),
            revenue: 0,
            transactions: 0,
            failed: 0,
            small_sold: 0,
            smallpro_sold: 0,
        });

        let mut prev_year_same_month_rev = 0_i64;
        let mut prev_year_dec_rev = 0_i64;
        let mut month_transactions_list = Vec::new();
        let mut seller_month_map: HashMap<String, (i64, i64, i64, i64, String, i64)> = HashMap::new();

        while let Some(d) = cursor.try_next().await? {
            let tx = doc_transaction(&d);
            if tx.year == year - 1 {
                if tx.status == "Success" {
                    if tx.month == month {
                        prev_year_same_month_rev += tx.price;
                    }
                    if tx.month == 12 {
                        prev_year_dec_rev += tx.price;
                    }
                }
                continue;
            }
            if tx.year != year || !(1..=12).contains(&tx.month) {
                continue;
            }
            let b = &mut yearly_buckets[(tx.month - 1) as usize];
            if tx.status == "Success" {
                b.revenue += tx.price;
                b.transactions += 1;
                if crate::is_pro_plan(&tx.plan) {
                    b.smallpro_sold += 1;
                } else {
                    b.small_sold += 1;
                }
            } else {
                b.failed += 1;
            }

            if tx.month == month {
                if tx.status == "Success" {
                    let e = seller_month_map.entry(tx.seller_id.clone()).or_insert((
                        0,
                        0,
                        0,
                        0,
                        tx.seller_name.clone(),
                        tx.seller_telegram_id,
                    ));
                    e.0 += tx.price;
                    e.1 += 1;
                    if crate::is_pro_plan(&tx.plan) {
                        e.3 += 1;
                    } else {
                        e.2 += 1;
                    }
                }
                month_transactions_list.push(tx);
            }
        }

        // Also count failed activities in this year/month from `seller_activities`
        let mut act_cursor = self
            .seller_activities_coll()
            .find(doc! { "year": year, "status": "Failed" })
            .await?;
        while let Some(d) = act_cursor.try_next().await? {
            let m = doc_i64(&d, "month") as u32;
            if (1..=12).contains(&m) {
                yearly_buckets[(m - 1) as usize].failed += 1;
            }
        }

        let sel = &yearly_buckets[(month - 1) as usize];
        let total_revenue = sel.revenue;
        let total_success = sel.transactions;
        let total_failed = sel.failed;
        let small_sold = sel.small_sold;
        let smallpro_sold = sel.smallpro_sold;
        let avg_transaction_value = if total_success > 0 {
            total_revenue / total_success
        } else {
            0
        };

        let mut ranking: Vec<SellerRankingRow> = seller_month_map
            .into_iter()
            .map(|(sid, (rev, cnt, sm, pr, sname, tuid))| {
                let uname = seller_lookup
                    .get(&sid)
                    .map(|s| s.username.clone())
                    .unwrap_or_default();
                SellerRankingRow {
                    rank: 0,
                    seller_id: sid,
                    seller_name: sname,
                    username: uname,
                    telegram_user_id: tuid,
                    total_transactions: cnt,
                    small_sold: sm,
                    smallpro_sold: pr,
                    total_revenue: rev,
                }
            })
            .collect();
        ranking.sort_by(|a, b| {
            b.total_revenue
                .cmp(&a.total_revenue)
                .then_with(|| b.total_transactions.cmp(&a.total_transactions))
        });
        for (i, r) in ranking.iter_mut().enumerate() {
            r.rank = i + 1;
        }
        let active_sellers_count = ranking.len() as i64;

        let prev_month_revenue = if month == 1 {
            prev_year_dec_rev
        } else {
            yearly_buckets[(month - 2) as usize].revenue
        };
        let ytd_revenue: i64 = yearly_buckets.iter().map(|b| b.revenue).sum();
        let best_rev = yearly_buckets
            .iter()
            .max_by_key(|b| b.revenue)
            .cloned()
            .unwrap();
        let best_tx = yearly_buckets
            .iter()
            .max_by_key(|b| b.transactions)
            .cloned()
            .unwrap();

        let comparison = MonthlyComparison {
            current_month_revenue: total_revenue,
            prev_month_revenue,
            mom_growth_pct: growth_pct(total_revenue, prev_month_revenue),
            same_month_prev_year_revenue: prev_year_same_month_rev,
            yoy_growth_pct: growth_pct(total_revenue, prev_year_same_month_rev),
            ytd_revenue,
            highest_revenue_month: if best_rev.revenue > 0 {
                best_rev.label
            } else {
                "-".to_string()
            },
            highest_revenue_amount: best_rev.revenue,
            highest_tx_month: if best_tx.transactions > 0 {
                best_tx.label
            } else {
                "-".to_string()
            },
            highest_tx_count: best_tx.transactions,
        };

        Ok(MonthlySalesReport {
            year,
            month,
            month_name: month_name_id(month).to_string(),
            total_revenue,
            total_success,
            total_failed,
            active_sellers_count,
            avg_transaction_value,
            small_sold,
            smallpro_sold,
            yearly_series: yearly_buckets.to_vec(),
            ranking,
            comparison,
            transactions: month_transactions_list,
        })
    }

    /// Complete detail report for a single seller (used by both Admin Seller Detail & Seller WebApp `/mysales`).
    pub async fn get_seller_detail(
        &self,
        seller_id: &str,
        year: Option<i32>,
        month: Option<u32>,
    ) -> Result<Option<SellerDetailReport>> {
        let Some(seller) = self.get_seller_by_id(seller_id).await? else {
            return Ok(None);
        };

        let now_wib = Utc::now().with_timezone(&Jakarta);
        let today_str = now_wib.format("%Y-%m-%d").to_string();
        let cur_year = now_wib.year();
        let cur_month = now_wib.month();
        let chart_year = year.unwrap_or(cur_year);

        let all_txs = self
            .list_transactions(Some(seller_id), None, None, None, None, None, 5000)
            .await?;
        let all_acts = self
            .list_activities(Some(seller_id), None, None, None, None, 500)
            .await?;

        let mut success_count = 0_i64;
        let mut total_revenue = 0_i64;
        let mut small_sold = 0_i64;
        let mut smallpro_sold = 0_i64;
        let mut today_revenue = 0_i64;
        let mut month_revenue = 0_i64;
        let mut month_transactions = 0_i64;
        let mut unpaid_period_start: Option<String> = None;
        let mut unpaid_period_end: Option<String> = None;
        let mut unpaid_tx_count = 0_i64;
        let mut unpaid_amount = 0_i64;

        let mut monthly: [MonthlyPoint; 12] = std::array::from_fn(|i| MonthlyPoint {
            month: (i + 1) as u32,
            label: month_name_id((i + 1) as u32).to_string(),
            revenue: 0,
            transactions: 0,
            failed: 0,
            small_sold: 0,
            smallpro_sold: 0,
        });

        for tx in &all_txs {
            if tx.status == "Success" {
                success_count += 1;
                total_revenue += tx.price;
                if tx.settlement_status == "Unpaid" || tx.settlement_status.is_empty() {
                    unpaid_tx_count += 1;
                    unpaid_amount += tx.price;
                    if !tx.date_wib.is_empty() {
                        unpaid_period_start = Some(match unpaid_period_start {
                            Some(cur) if cur <= tx.date_wib => cur,
                            _ => tx.date_wib.clone(),
                        });
                        unpaid_period_end = Some(match unpaid_period_end {
                            Some(cur) if cur >= tx.date_wib => cur,
                            _ => tx.date_wib.clone(),
                        });
                    }
                }
                if crate::is_pro_plan(&tx.plan) {
                    smallpro_sold += 1;
                } else {
                    small_sold += 1;
                }
                if tx.date_wib == today_str {
                    today_revenue += tx.price;
                }
                if tx.year == cur_year && tx.month == cur_month {
                    month_revenue += tx.price;
                    month_transactions += 1;
                }
                if tx.year == chart_year && (1..=12).contains(&tx.month) {
                    let b = &mut monthly[(tx.month - 1) as usize];
                    b.revenue += tx.price;
                    b.transactions += 1;
                    if crate::is_pro_plan(&tx.plan) {
                        b.smallpro_sold += 1;
                    } else {
                        b.small_sold += 1;
                    }
                }
            }
        }

        let settlements = self.list_settlements(Some(seller_id), None, 100).await?;
        let pending_settlement = settlements.iter().find(|s| s.status == "Pending").cloned();

        let failed_count = all_acts.iter().filter(|a| a.status == "Failed").count() as i64;
        let avg_transaction = if success_count > 0 {
            total_revenue / success_count
        } else {
            0
        };

        let filtered_txs: Vec<SellerTransaction> = all_txs
            .into_iter()
            .filter(|tx| {
                if let Some(y) = year {
                    if tx.year != y {
                        return false;
                    }
                }
                if let Some(m) = month {
                    if tx.month != m {
                        return false;
                    }
                }
                true
            })
            .take(500)
            .collect();

        Ok(Some(SellerDetailReport {
            seller,
            success_count,
            failed_count,
            total_revenue,
            avg_transaction,
            small_sold,
            smallpro_sold,
            today_revenue,
            month_revenue,
            month_transactions,
            unpaid_period_start,
            unpaid_period_end,
            unpaid_tx_count,
            unpaid_amount,
            pending_settlement,
            settlements,
            monthly_performance: monthly.to_vec(),
            activities: all_acts.into_iter().take(200).collect(),
            transactions: filtered_txs,
        }))
    }
}

/// Convert `DateTime<Utc>` to WIB formatted string (`DD-MM-YYYY HH:MM WIB`).
pub fn format_wib_timestamp(ts: i64) -> String {
    DateTime::<Utc>::from_timestamp(ts, 0)
        .map(|dt| {
            let j = dt.with_timezone(&Jakarta);
            format!(
                "{:02}-{:02}-{} {:02}:{:02} WIB",
                j.day(),
                j.month(),
                j.year(),
                j.hour(),
                j.minute()
            )
        })
        .unwrap_or_else(|| "-".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_idr_and_calculates_sale_amount_safely() {
        assert_eq!(format_idr(0), "Rp0");
        assert_eq!(format_idr(15_000), "Rp15.000");
        assert_eq!(format_idr(1_500_000), "Rp1.500.000");
        assert_eq!(calculate_sale_amount(15_000, 3), 45_000);
        assert_eq!(calculate_sale_amount(25_000, 12), 300_000);
        assert_eq!(calculate_sale_amount(-500, 3), 0);
        assert_eq!(growth_pct(200, 100), 100.0);
        assert_eq!(growth_pct(150, 200), -25.0);
        assert_eq!(growth_pct(100, 0), 100.0);
        assert_eq!(month_name_id(1), "Januari");
        assert_eq!(month_name_id(12), "Desember");
        assert_eq!(format_wib_date_short("2026-12-05"), "05 Des 2026");
        assert_eq!(
            format_period_range("2026-12-01", "2026-12-05"),
            "01 Des 2026 – 05 Des 2026"
        );
        assert_eq!(format_period_range("2026-12-05", "2026-12-05"), "05 Des 2026");
        assert_eq!(format_period_range("", ""), "-");

        let mut tx = SellerTransaction {
            transaction_id: "TRX-20261205-00001".to_string(),
            source_key: "1:1".to_string(),
            seller_id: "SLR-0001".to_string(),
            seller_name: "Farid".to_string(),
            seller_telegram_id: 1,
            target_user_id: 2,
            target_username: "buyer".to_string(),
            target_name: "Buyer".to_string(),
            plan: "small".to_string(),
            command: "/small".to_string(),
            months: 1,
            unit_price: 15_000,
            price: 15_000,
            date_wib: "2026-12-05".to_string(),
            time_wib: "21:00:00".to_string(),
            year: 2026,
            month: 12,
            created_ts: 1_000,
            status: "Success".to_string(),
            settlement_id: String::new(),
            settlement_status: "Unpaid".to_string(),
            prev_date_end_ts: None,
            had_prem_before: false,
        };
        assert!(is_auto_undo_eligible(&tx, 1_300, false));
        assert!(!is_auto_undo_eligible(&tx, 1_300, true)); // buyer logged in -> needs Owner approval
        assert!(!is_auto_undo_eligible(&tx, 1_700, false)); // > 10 mins -> needs Owner approval
        tx.had_prem_before = true;
        assert!(!is_auto_undo_eligible(&tx, 1_300, false)); // renewal -> needs Owner approval
    }
}
