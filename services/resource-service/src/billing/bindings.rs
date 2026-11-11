//! Authenticated readiness reads happen before opening any ledger transaction.
use super::BillingError;
use contracts::platform::{BillingBinding, BillingBindings};

pub struct BindingClients {
    http: reqwest::Client,
    tokens: auth::ServiceTokenClient,
    supervisor: reqwest::Url,
    experiment: reqwest::Url,
}
impl BindingClients {
    pub fn new(
        ca_pem: &[u8],
        tokens: auth::ServiceTokenClient,
        supervisor: reqwest::Url,
        experiment: reqwest::Url,
    ) -> Result<Self, BillingError> {
        for base in [&supervisor, &experiment] {
            if base.scheme() != "https"
                || !base.username().is_empty()
                || base.password().is_some()
                || base.query().is_some()
                || base.fragment().is_some()
            {
                return Err(BillingError::Invalid);
            }
        }
        let ca = reqwest::Certificate::from_pem(ca_pem)
            .map_err(|_| BillingError::BindingServiceUnavailable)?;
        let http = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(ca)
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|_| BillingError::BindingServiceUnavailable)?;
        Ok(Self {
            http,
            tokens,
            supervisor,
            experiment,
        })
    }
    async fn read(
        &self,
        base: &reqwest::Url,
        path: &str,
        audience: &str,
    ) -> Result<Vec<BillingBinding>, BillingError> {
        let mut headers = axum::http::HeaderMap::new();
        self.tokens
            .bearer_auth_for(
                &mut headers,
                audience,
                &std::collections::BTreeSet::from(["invoke".into()]),
            )
            .await
            .map_err(|_| BillingError::BindingServiceUnavailable)?;
        let url = base.join(path).map_err(|_| BillingError::Invalid)?;
        let response = self
            .http
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|_| BillingError::BindingServiceUnavailable)?;
        if !response.status().is_success() {
            return Err(BillingError::BindingServiceUnavailable);
        }
        Ok(response
            .json::<BillingBindings>()
            .await
            .map_err(|_| BillingError::BindingServiceUnavailable)?
            .bindings)
    }
    pub(super) async fn bindings(&self) -> Result<Vec<BillingBinding>, BillingError> {
        let (mut supervisor, experiment) = tokio::try_join!(
            self.read(
                &self.supervisor,
                "/internal/v1/billing-bindings/readiness",
                "labweaver-supervisor"
            ),
            self.read(
                &self.experiment,
                "/internal/v1/billing-bindings",
                "labweaver-experiment"
            )
        )?;
        supervisor.extend(experiment);
        Ok(supervisor)
    }
}
