# Changelog

## Unreleased

### Added

- Export the five background workers' process-local health and intentional drain
  state as Prometheus gauges on a dedicated private `/metrics` listener.
- Configure the listener with `METRICS_BIND_ADDR` (default `127.0.0.1:9091`),
  independently of public and replica-dispatch routes.
- Document per-Pod platform discovery, monitoring-only network access, alert
  queries and the external staging/production evidence required by #3147/#2279.
