use super::{Account, AcmeClient};

impl AcmeClient {
    pub(in crate::services::acme) fn from_account(account: Account) -> Self {
        Self { account }
    }
}
