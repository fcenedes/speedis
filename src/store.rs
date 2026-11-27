use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use redis::{
    ConnectionAddr, ConnectionInfo, FromRedisValue, IntoConnectionInfo, ProtocolVersion,
    RedisConnectionInfo,
    aio::{ConnectionLike, ConnectionManager, ConnectionManagerConfig},
};
use serde_json::Value;

use crate::{breaker::Breaker, config};

#[derive(Clone)]
pub(crate) struct Store {
    connection: ConnectionManager,
    breaker: Option<Arc<Breaker>>,
}

pub(crate) fn client(options: &Value) -> Result<redis::Client> {
    let socket = &options["socket"];
    let mut info = if let Some(url) = options["url"].as_str() {
        url.into_connection_info().context("Invalid Redis URL")?
    } else {
        let host = socket["host"].as_str().unwrap_or("127.0.0.1").to_owned();
        let port = u16::try_from(socket["port"].as_u64().unwrap_or(6379))?;
        let addr = if let Some(path) = socket["path"].as_str() {
            ConnectionAddr::Unix(PathBuf::from(path))
        } else if socket["tls"].as_bool() == Some(true) {
            ConnectionAddr::TcpTls {
                host,
                port,
                insecure: socket["rejectUnauthorized"].as_bool() == Some(false),
                tls_params: None,
            }
        } else {
            ConnectionAddr::Tcp(host, port)
        };
        ConnectionInfo {
            addr,
            redis: RedisConnectionInfo {
                db: options["database"].as_i64().unwrap_or_default(),
                username: options["username"].as_str().map(str::to_owned),
                password: options["password"].as_str().map(str::to_owned),
                ..Default::default()
            },
        }
    };
    info.redis.protocol = ProtocolVersion::RESP3;
    Ok(redis::Client::open(info)?)
}

impl Store {
    pub async fn connect(
        client: redis::Client,
        timeout: Option<i64>,
        breaker: Option<config::Breaker>,
    ) -> Result<Self> {
        let mut options =
            ConnectionManagerConfig::new().set_connection_timeout(Duration::from_secs(5));
        if let Some(timeout) = timeout.filter(|timeout| *timeout > 0) {
            options = options.set_response_timeout(Duration::from_millis(timeout as u64));
        }
        let connection = ConnectionManager::new_with_config(client, options).await?;
        Ok(Self {
            connection,
            breaker: Breaker::new(breaker).map(Arc::new),
        })
    }

    pub fn is_open(&self) -> bool {
        self.breaker.as_deref().is_some_and(Breaker::is_open)
    }

    async fn query<T: FromRedisValue>(&self, command: &redis::Cmd) -> Result<T> {
        let permit = self
            .breaker
            .as_deref()
            .map(Breaker::enter)
            .transpose()
            .map_err(|_| anyhow::anyhow!("Redis circuit breaker is unavailable"))?;
        let result = command.query_async(&mut self.connection.clone()).await;
        if let Some(permit) = permit {
            permit.complete(result.is_ok());
        }
        Ok(result?)
    }

    pub async fn json_get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.query(redis::cmd("JSON.GET").arg(key)).await
    }

    pub async fn write(
        &self,
        key: &str,
        value: Vec<u8>,
        ttl: i64,
        lock: Option<(&str, &str)>,
    ) -> Result<()> {
        // Check the lease and publish the value and TTL atomically. A slow
        // upstream may finish after the lease has passed to a different owner.
        const WRITE: &str = "
            if #KEYS == 2 and redis.call('GET', KEYS[2]) ~= ARGV[3] then return 0 end
            redis.call('JSON.SET', KEYS[1], '$', ARGV[1])
            if tonumber(ARGV[2]) > 0 then redis.call('EXPIRE', KEYS[1], ARGV[2]) end
            return 1";
        let mut invocation = redis::cmd("EVAL");
        invocation
            .arg(WRITE)
            .arg(if lock.is_some() { 2 } else { 1 })
            .arg(key);
        if let Some((lock_key, _)) = lock {
            invocation.arg(lock_key);
        }
        invocation.arg(value).arg(ttl);
        if let Some((_, token)) = lock {
            invocation.arg(token);
        }
        self.query::<u32>(&invocation).await?;
        Ok(())
    }

    pub async fn unlink(&self, keys: &[String]) -> Result<u64> {
        // Administrative purges retain access to Redis when the cache circuit is open.
        Ok(redis::cmd("UNLINK")
            .arg(keys)
            .query_async(&mut self.connection.clone())
            .await?)
    }

    pub async fn unlink_cache_entry(&self, key: &str, lock: Option<(&str, &str)>) -> Result<()> {
        match lock {
            Some((lock_key, token)) => {
                let script = "if redis.call('GET', KEYS[2]) == ARGV[1] then return redis.call('UNLINK', KEYS[1]) end return 0";
                self.query::<u64>(
                    redis::cmd("EVAL")
                        .arg(script)
                        .arg(2)
                        .arg(key)
                        .arg(lock_key)
                        .arg(token),
                )
                .await?;
            }
            None => {
                self.query::<u64>(redis::cmd("UNLINK").arg(key)).await?;
            }
        }
        Ok(())
    }

    pub async fn scan_unlink(&self, pattern: &str) -> Result<u64> {
        let mut connection = self.connection.clone();
        let mut cursor = 0_u64;
        let mut total = 0;
        loop {
            let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(pattern)
                .arg("COUNT")
                .arg(100)
                .query_async(&mut connection)
                .await?;
            if !keys.is_empty() {
                total += self.unlink(&keys).await?;
            }
            if next == 0 {
                return Ok(total);
            }
            cursor = next;
        }
    }

    pub async fn acquire(&self, key: &str, token: &str, ttl: u64) -> Result<bool> {
        let response: Option<String> = self
            .query(
                redis::cmd("SET")
                    .arg(key)
                    .arg(token)
                    .arg("NX")
                    .arg("PX")
                    .arg(ttl),
            )
            .await?;
        Ok(response.as_deref() == Some("OK"))
    }

    pub async fn release(&self, key: &str, token: &str) -> Result<()> {
        let script = "if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('UNLINK', KEYS[1]) end return 0";
        // Release only our lease even if the breaker opened during the fetch.
        self.connection
            .clone()
            .req_packed_command(redis::cmd("EVAL").arg(script).arg(1).arg(key).arg(token))
            .await?;
        Ok(())
    }

    pub async fn increment_variant(&self, key: &str, variant: &str) -> Result<()> {
        self.query::<f64>(redis::cmd("ZINCRBY").arg(key).arg(1).arg(variant))
            .await?;
        Ok(())
    }
}
