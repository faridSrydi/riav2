use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserbotRecord {
    pub user_id: i64,
    pub api_id: i32,
    pub api_hash: String,
    pub session_string: String,
    pub grammers_session: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopCommandStat {
    pub cmd: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuggestionItem {
    pub id: String,
    pub ticket_id: String,
    pub text: String,
    pub user_id: Option<i64>,
    pub user_name: String,
    pub username: Option<String>,
}
