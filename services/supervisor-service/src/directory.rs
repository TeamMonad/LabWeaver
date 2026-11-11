//! Realm user search uses a separate HTTPS service account with view-users only.
use crate::Error;
use auth::ServiceTokenClient;
use contracts::platform::DirectoryUser;
use serde::Deserialize;

#[derive(Clone)]
pub struct Directory {
    pub http: reqwest::Client,
    pub tokens: ServiceTokenClient,
    pub admin_base: reqwest::Url,
    pub issuer: String,
}
impl Directory {
    pub fn validate(&self) -> Result<(), Error> {
        if self.admin_base.scheme() != "https"
            || !self.admin_base.path().ends_with('/')
            || !self.admin_base.username().is_empty()
            || self.admin_base.password().is_some()
            || self.admin_base.query().is_some()
            || self.admin_base.fragment().is_some()
        {
            return Err(Error::invalid(
                "Directory requires an HTTPS realm admin URL",
            ));
        }
        Ok(())
    }
    pub async fn search(&self, query: &str) -> Result<Vec<DirectoryUser>, Error> {
        self.validate()?;
        let query = query.trim();
        if query.is_empty() || query.len() > 200 {
            return Err(Error::invalid("Directory query must contain 1–200 bytes"));
        }
        let mut url = self.admin_base.join("users").map_err(|_| unavailable())?;
        url.query_pairs_mut()
            .append_pair("search", query)
            .append_pair("first", "0")
            .append_pair("max", "50")
            .append_pair("briefRepresentation", "false");
        let token = self
            .tokens
            .access_token()
            .await
            .map_err(|_| unavailable())?;
        let response = self
            .http
            .get(url)
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| unavailable())?;
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let users: Vec<User> = response.json().await.map_err(|_| unavailable())?;
        Ok(users
            .into_iter()
            .take(50)
            .map(|user| {
                let name = format!(
                    "{} {}",
                    user.first_name.unwrap_or_default(),
                    user.last_name.unwrap_or_default()
                );
                let display_name = if name.trim().is_empty() {
                    user.username.clone()
                } else {
                    name.trim().to_owned()
                };
                DirectoryUser {
                    issuer: self.issuer.clone(),
                    subject_id: user.id,
                    username: user.username,
                    display_name,
                    email: user.email,
                }
            })
            .collect())
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    id: String,
    username: String,
    first_name: Option<String>,
    last_name: Option<String>,
    email: Option<String>,
}
fn unavailable() -> Error {
    Error::new(
        http::StatusCode::SERVICE_UNAVAILABLE,
        "capability_unavailable",
        "Realm directory search unavailable",
    )
}
