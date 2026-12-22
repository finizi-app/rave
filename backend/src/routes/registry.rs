//! Route registration. Each routes module builds its routes as [`Routes`]
//! (`pub(crate) fn routes() -> Routes`) and `create_router` merges them and
//! adds the outer layers. Next to each route the module declares what the
//! demo (DEMO_MODE, see `crate::demo`) allows on it: changes are refused
//! unless declared with [`Routes::demo`], reads are allowed unless the route
//! is [`Routes::demo_hidden`]. The demo's guard reads these declarations,
//! so a new route cannot be opened in the demo by accident.
//!
//! [`Routes::authed`] puts the session check and CSRF in front of a group,
//! the pair nearly every route has; the variants for the special cases
//! (password change allowed, administration) are spelled out where used.

use std::convert::Infallible;
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::http::Method;
use axum::middleware;
use axum::response::IntoResponse;
use axum::routing::{MethodRouter, Route};
use tower::{Layer, Service};
use tower_governor::governor::{GovernorConfig, GovernorConfigBuilder};

use crate::auth::csrf::csrf_protection;
use crate::auth::middleware::auth_guard;
pub(crate) use crate::demo::Class as Demo;
use crate::demo::RouteRule;

use super::RealIpKeyExtractor;

/// Routes and what the demo makes of each.
#[must_use]
pub(crate) struct Routes {
    router: Router,
    rules: Vec<RouteRule>,
}

impl Default for Routes {
    fn default() -> Self {
        Self::new()
    }
}

impl Routes {
    pub(crate) fn new() -> Self {
        Routes { router: Router::new(), rules: Vec::new() }
    }

    /// A route (as `Router::route`). The demo refuses its changes and allows
    /// its reads until told otherwise by the calls that follow.
    pub(crate) fn route(mut self, path: &str, method_router: MethodRouter) -> Self {
        self.router = self.router.route(path, method_router);
        self.rules.push(RouteRule::new(path));
        self
    }

    /// A route to a service (as `Router::route_service`).
    pub(crate) fn route_service<T>(mut self, path: &str, service: T) -> Self
    where
        T: Service<Request, Error = Infallible> + Clone + Send + Sync + 'static,
        T::Response: IntoResponse,
        T::Future: Send + 'static,
    {
        self.router = self.router.route_service(path, service);
        self.rules.push(RouteRule::new(path));
        self
    }

    fn last(&mut self) -> &mut RouteRule {
        self.rules.last_mut().expect("a demo rule follows a route")
    }

    /// The demo allows `method` on the route just added, counted against `class`.
    pub(crate) fn demo(mut self, method: Method, class: Demo) -> Self {
        self.last().allow(method, class, None);
        self
    }

    /// As [`Routes::demo`], and the demo keeps at most `cap` rows in `table`
    /// (the change adds one).
    pub(crate) fn demo_capped(mut self, method: Method, class: Demo, table: &'static str, cap: i64) -> Self {
        self.last().allow(method, class, Some((table, cap)));
        self
    }

    /// The demo refuses reads of the route just added too (other visitors'
    /// data, lookups on other servers, refused features).
    pub(crate) fn demo_hidden(mut self) -> Self {
        self.last().hidden = true;
        self
    }

    /// The demo refuses every route so far, reads included, whatever they
    /// declared (a group reused under administration).
    pub(crate) fn demo_hidden_all(mut self) -> Self {
        self.rules.iter_mut().for_each(RouteRule::hide);
        self
    }

    pub(crate) fn merge(mut self, other: Routes) -> Self {
        self.router = self.router.merge(other.router);
        self.rules.extend(other.rules);
        self
    }

    pub(crate) fn nest(mut self, prefix: &str, other: Routes) -> Self {
        self.router = self.router.nest(prefix, other.router);
        self.rules.extend(other.rules.into_iter().map(|r| r.prefixed(prefix)));
        self
    }

    /// A layer around every route so far (as `Router::layer`).
    pub(crate) fn layer<L>(mut self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        self.router = self.router.layer(layer);
        self
    }

    /// A signed-in session and the CSRF header for every route so far:
    /// CSRF (outer), then `auth_guard`, then the route's own layers.
    pub(crate) fn authed(self) -> Self {
        self.layer(middleware::from_fn(auth_guard)).layer(middleware::from_fn(csrf_protection))
    }

    pub(crate) fn into_parts(self) -> (Router, Vec<RouteRule>) {
        (self.router, self.rules)
    }
}

/// Per-address rate limits (`GovernorLayer::new(limits.config(...))`),
/// keyed by the client address as `TRUSTED_PROXIES` says.
#[derive(Clone)]
pub(crate) struct RateLimits {
    keys: RealIpKeyExtractor,
}

impl RateLimits {
    pub(crate) fn new(keys: RealIpKeyExtractor) -> Self {
        RateLimits { keys }
    }

    /// A bucket of `burst` requests per address, one more every `period`.
    pub(crate) fn config(
        &self,
        period: Duration,
        burst: u32,
    ) -> GovernorConfig<RealIpKeyExtractor, ::governor::middleware::NoOpMiddleware> {
        GovernorConfigBuilder::default()
            .key_extractor(self.keys.clone())
            .period(period)
            .burst_size(burst)
            .finish()
            .expect("valid governor config")
    }
}
