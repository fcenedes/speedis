# Getting Started
This repository includes a Docker Compose configuration file to ease the deployment and testing of Speedis end-to-end (Redis, the mock origin servers, HAProxy as reverse proxy, Prometheus and Grafana).
## **Prerequisites**  
Ensure you have the following installed:
- [Docker](https://docs.docker.com/get-docker/)  
- [Docker Compose](https://docs.docker.com/compose/)
- [OpenSSL](https://www.openssl.org/)
- [Redis-Cli](https://redis.io/docs/latest/develop/tools/cli/)
## **Clone the repository**  
```sh
git clone https://github.com/fcenedes/speedis.git
cd speedis
```
## **Generate self signed certificate**
Some Speedis components require or support HTTPS traffic, which requires generating SSL certificates.
You can generate all the necessary certificates with a single command.
The certificates are generated using the Speedis Root CA certificate located in the ./ca/certs directory.
```sh
./generate_certificates.sh
```
or create them individually if needed.
### CA Certificate
The Speedis Root CA certificate is used to sign the certificates of the other components.
```sh
./ca/generate_certificate.sh
```
### Mocks Server
The Rust mock server negotiates HTTP/1.1 and HTTP/2 over TLS.
In practice, HTTP/2 is effectively tied to HTTPS, since browsers only support HTTP/2 over secure connections.
The supported domains are mocks and mocks.localhost
```sh
./mocks/generate_certificate.sh
```
### Speedis
The speedis server can run over HTTPS 1.x & HTTP/2.
In practice, HTTP/2 is effectively tied to HTTPS, since browsers only support HTTP/2 over secure connections.
The supported domains are speedis and speedis.localhost.
```sh
./conf/generate_certificate.sh
```
### HAProxy
The supported domains are: speedis, speedis.localhost, mocks, mocks.localhost, mocks2 & mocks2.localhost
```sh
./3rparties/haproxy/generate_certificate.sh
```

## **Start the environment**
Run the following command to start all services:  
```sh
docker compose up --build
```
This will start:
- **Redis**: in-memory shared data storage.
- **HAProxy**: reverse proxy (TLS termination, domain-to-origin routing).
- **Speedis**: the Rust caching service.
- **Mocks**: mocked origin server with HTTP/1.1 and HTTP/2 over TLS.
- **Prometheus**: scrapes Speedis metrics from `http://speedis:3003/metrics`.
- **Grafana**: visualizes the Prometheus metrics (see [Grafana.md](./Grafana.md)).
## **Verify the setup**  
Check the running containers:  
```sh
docker ps
```
You should see all containers (`speedis`, `haproxy`, etc.) running.

## **Access Services**  

To access the different services deployed in Docker from the local environment, it is needed to define the following DNS resolutions.

```
127.0.0.1	mocks.localhost
127.0.0.1	mocks2.localhost
127.0.0.1	speedis.localhost
127.0.0.1	haproxy.localhost
127.0.0.1	redis.localhost
127.0.0.1	prometheus.localhost
127.0.0.1	grafana.localhost
```

These URLs provide access to the consoles of certain tools and their associated metrics.
- **HAProxy** → `http://haproxy.localhost:8404/stats` `http://haproxy.localhost:8405/metrics`

- **Speedis (Metrics)** → `http://speedis.localhost:3003/metrics`
- **Grafana** → `http://grafana.localhost:3000` (User: `admin`, Password: `grafana`)
- **Prometheus** → `http://prometheus.localhost:9090`

You can find examples of request to the different services in [./Requests.md](./Requests.md)

## **Environment variables**

See [EnvironmentVariables.md](./EnvironmentVariables.md) for the configuration store and runtime options. The bundled origin points to the self-signed mock and sets its own TLS verification option.

Compose mounts the demo certificates read-only. It runs the mock with a user that can read the locally generated key. Override `SPEEDIS_MOCK_USER` with a UID and GID that can read that key if you want to use a different user.

## **Load origin configuration**  
Speedis can load origin configurations from either local files or a Redis database.
If the database is used, the origin configuration must be inserted into it before running Speedis.
Start Redis.
```sh
docker compose up redis -d
```
Load the origin configurations
```sh
./conf/loadConfigsToRedis.sh
```
Start the rest of the service including Speedis
```sh
docker compose up --build
```

## **Stopping the environment**
To stop all containers, run:  
```sh
docker compose down
```
or to stop all containers and delete the Prometheus data volumen, run:  
```sh
docker compose down -v
```
## Running Speedis on the host

Stop the Compose proxy and point the origin JSON files at the Redis and mock ports published on the host. For the sample cache origin, use `redis://127.0.0.1:6379` and `https://mocks.localhost:3030`.

```sh
docker compose stop speedis
cargo run --release --locked
```
