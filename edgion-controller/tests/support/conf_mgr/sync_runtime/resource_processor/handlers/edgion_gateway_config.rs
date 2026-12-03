use super::*;

impl Default for EdgionGatewayConfigHandler {
    fn default() -> Self {
        Self::new(GatewayClassOwnership::new(
            crate::conf_mgr::conf_center::common::DEFAULT_CONTROLLER_NAME.into(),
        ))
    }
}
