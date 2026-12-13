use crate::db::Pool;

use crate::address::TronAddress;
use crate::config::AppEnv;
use crate::payment::Network;

/// Shared API process state. The worker builds the same type for its probes.
#[derive(Clone)]
pub struct ApiState {
    pub service: &'static str,
    pub pool: Pool,
    pub public_base_url: String,
    pub default_expiry_seconds: u64,
    pub app_env: AppEnv,
    pub dashboard_registration_open: bool,
    pub base_enabled: bool,
    pub tron_scanner_network: Option<Network>,
    pub tron_usdt_contract: Option<TronAddress>,
}

impl ApiState {
    #[must_use]
    pub fn new(
        service: &'static str,
        pool: impl Into<Pool>,
        public_base_url: impl Into<String>,
        default_expiry_seconds: u64,
        app_env: AppEnv,
    ) -> Self {
        Self {
            service,
            pool: pool.into(),
            public_base_url: public_base_url.into(),
            default_expiry_seconds,
            app_env,
            dashboard_registration_open: app_env != AppEnv::Production,
            base_enabled: false,
            tron_scanner_network: None,
            tron_usdt_contract: None,
        }
    }

    #[must_use]
    pub fn with_dashboard_registration(mut self, open: bool) -> Self {
        self.dashboard_registration_open = open;
        self
    }

    #[must_use]
    pub fn with_base(mut self, enabled: bool) -> Self {
        self.base_enabled = enabled;
        self
    }
    #[must_use]
    pub fn with_tron_scanner(mut self, network: Option<Network>) -> Self {
        self.tron_scanner_network = network;
        self
    }
    #[must_use]
    pub fn with_tron_usdt_contract(mut self, contract: Option<TronAddress>) -> Self {
        self.tron_usdt_contract = contract;
        self
    }
}
