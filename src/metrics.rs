use std::time::Duration;

use axum::{body::Body, http::header, response::Response};
use prometheus::{
    Encoder, GaugeVec, HistogramOpts, HistogramVec, IntCounterVec, Opts, Registry, TextEncoder,
};

pub(crate) struct Metrics {
    registry: Registry,
    connections: GaugeVec,
    requests: IntCounterVec,
    responses: IntCounterVec,
    cacheable: IntCounterVec,
    durations: HistogramVec,
    upstream_errors: IntCounterVec,
    upstream_durations: HistogramVec,
}

impl Metrics {
    pub fn new() -> prometheus::Result<Self> {
        let registry = Registry::new();
        #[cfg(target_os = "linux")]
        registry.register(Box::new(
            prometheus::process_collector::ProcessCollector::for_self(),
        ))?;
        let connections = GaugeVec::new(
            Opts::new(
                "speedis_tcp_connections",
                "Number of active TCP connections",
            ),
            &["worker_id"],
        )?;
        let requests = IntCounterVec::new(
            Opts::new("speedis_http_requests_total", "HTTP requests to Speedis"),
            &["origin", "target", "method"],
        )?;
        let responses = IntCounterVec::new(
            Opts::new(
                "speedis_http_responses_total",
                "HTTP responses from Speedis",
            ),
            &["origin", "target", "statusCode", "cacheStatus"],
        )?;
        let cacheable = IntCounterVec::new(
            Opts::new(
                "speedis_cacheable_requests_total",
                "Cacheable requests per URL pattern and cache status",
            ),
            &["origin", "urlPattern", "cacheStatus"],
        )?;
        let durations = HistogramVec::new(
            HistogramOpts::new(
                "speedis_http_responses_duration",
                "HTTP request duration in milliseconds",
            )
            .buckets(vec![
                0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1., 2.5, 5., 10.,
            ]),
            &["origin", "target", "statusCode", "cacheStatus"],
        )?;
        let upstream_errors = IntCounterVec::new(
            Opts::new(
                "speedis_upstream_requests_errors_total",
                "Upstream request failures without an HTTP response",
            ),
            &["origin", "method", "code"],
        )?;
        let upstream_durations = HistogramVec::new(
            HistogramOpts::new(
                "speedis_upstream_requests_duration",
                "Upstream request duration in milliseconds",
            )
            .buckets(vec![
                1., 5., 10., 25., 50., 100., 250., 500., 1000., 2500., 5000., 10000.,
            ]),
            &["origin", "method", "statusCode"],
        )?;
        registry.register(Box::new(connections.clone()))?;
        registry.register(Box::new(requests.clone()))?;
        registry.register(Box::new(responses.clone()))?;
        registry.register(Box::new(cacheable.clone()))?;
        registry.register(Box::new(durations.clone()))?;
        registry.register(Box::new(upstream_errors.clone()))?;
        registry.register(Box::new(upstream_durations.clone()))?;
        Ok(Self {
            registry,
            connections,
            requests,
            responses,
            cacheable,
            durations,
            upstream_errors,
            upstream_durations,
        })
    }

    pub fn request(&self, origin: &str, target: &str, method: &str) {
        self.requests
            .with_label_values(&[origin, target, method])
            .inc();
    }

    pub fn response(&self, labels: [&str; 4], pattern: Option<&str>, duration: Duration) {
        self.responses.with_label_values(&labels).inc();
        self.durations
            .with_label_values(&labels)
            .observe(duration.as_secs_f64() * 1000.);
        if let Some(pattern) = pattern {
            self.cacheable
                .with_label_values(&[labels[0], pattern, labels[3]])
                .inc();
        }
    }

    pub fn upstream(
        &self,
        origin: &str,
        method: &str,
        duration: Duration,
        result: Result<&str, &str>,
    ) {
        match result {
            Ok(status) => self
                .upstream_durations
                .with_label_values(&[origin, method, status])
                .observe(duration.as_secs_f64() * 1000.),
            Err(code) => self
                .upstream_errors
                .with_label_values(&[origin, method, code])
                .inc(),
        }
    }

    pub fn render(&self, connections: usize) -> prometheus::Result<Response> {
        self.connections
            .with_label_values(&["1"])
            .set(connections as f64);
        let encoder = TextEncoder::new();
        let mut buffer = Vec::new();
        encoder.encode(&self.registry.gather(), &mut buffer)?;
        let mut response = Response::new(Body::from(buffer));
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        );
        Ok(response)
    }
}
