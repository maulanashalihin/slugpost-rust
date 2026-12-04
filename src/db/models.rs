#[allow(dead_code)] // email is also read by session display
pub struct UserRow {
    pub id: i64,
    pub email: String,
    pub name: String,
    pub password_hash: String,
    pub google_id: Option<String>,
    pub verified: bool,
    pub role: String,
}
