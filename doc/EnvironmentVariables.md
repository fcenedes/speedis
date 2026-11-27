# Environment variables

Speedis reads the main and per-origin settings from JSON. These environment variables select the configuration source and control startup. [Configuration reference](./Configuration.md)

| Variable | Default | Purpose |
|---|---|---|
| `SPEEDIS_CONFIG_FILE` | `conf/speedis.json` | Path to the local main configuration. Origin files are read from `localOriginsConfigs` in that document or from `conf/origins`. |
| `USE_REDIS_CONFIG` | Unset | A nonempty value loads the main document and its `originsConfigsKeys` from RedisJSON. |
| `SPEEDIS_CONFIG_KEY` | `speedis:config:main` | Redis key for the main document. |
| `REDIS_URL` | Unset | Connection URL for the configuration Redis. Takes precedence over the individual fields below. |
| `REDIS_HOST` | `127.0.0.1` | Configuration Redis hostname. |
| `REDIS_PORT` | `6379` | Configuration Redis TCP port. |
| `REDIS_DB` | `0` | Configuration Redis database number. |
| `REDIS_USER` | Unset | Configuration Redis ACL username. |
| `REDIS_PASS` | Unset | Configuration Redis password. The individual fields accept credentials with special characters directly. |
| `SPEEDIS_BIND` | `::` | IP address for the traffic and metrics listeners. Use `127.0.0.1` for a loopback-only instance. |
| `RUST_LOG` | `fastify.logger.level` or `info` | Tracing filter for the Speedis process. |
| `NODE_TLS_REJECT_UNAUTHORIZED` | Unset | Compatibility setting. A value of `0` allows untrusted upstream TLS certificates. |

The `REDIS_*` variables configure the bootstrap store. Each origin configures its cache Redis separately through `redis.redisOptions`.

The `speedis-mocks` binary accepts `SPEEDIS_MOCK_BIND` (default `::`), `SPEEDIS_MOCK_PORT` (default 3030), `SPEEDIS_MOCK_CERT` and `SPEEDIS_MOCK_KEY`. Certificate and key paths default to `mocks/certs/mocks.crt` and `mocks/certs/mocks.key`. Set `SPEEDIS_MOCK_HTTP=1` to run the mock over cleartext HTTP.
