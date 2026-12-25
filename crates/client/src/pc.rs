//! HTTP on the PC, for the simulator and the tests.

use std::sync::Arc;
use std::time::Duration;

use http::{Request, Response};

use crate::api::Http;

struct Pc(ureq::Agent);

pub fn http() -> Arc<dyn Http> {
    let config = ureq::Agent::config_builder().http_status_as_error(false);
    Arc::new(Pc(config.build().into()))
}

impl Http for Pc {
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Response<Vec<u8>>, String> {
        let (parts, body) = request.into_parts();
        let answer = if body.is_empty() {
            let request = self.0.configure_request(Request::from_parts(parts, ()));
            self.0.run(request.timeout_global(Some(timeout)).build())
        } else {
            let request = self.0.configure_request(Request::from_parts(parts, body));
            self.0.run(request.timeout_global(Some(timeout)).build())
        };
        let (parts, mut body) = answer.map_err(|e| e.to_string())?.into_parts();
        let body = body.read_to_vec().map_err(|e| e.to_string())?;
        Ok(Response::from_parts(parts, body))
    }
}
