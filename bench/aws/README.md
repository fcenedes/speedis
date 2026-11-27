# Two-host AWS benchmark

Terraform creates two temporary Amazon Linux EC2 instances on the same subnet. One runs Speedis, the mock origin, and the load generator. The other runs Redis 8.4.3 with RedisJSON. The instances use a private TCP connection for Redis. The Speedis security group has no inbound rules. The Redis security group accepts port 6379 from the Speedis security group. Temporary AWS resources carry `owner=florent_cenedese`.

The run covers cleartext HTTP/1.1, TLS with HTTP/1.1, and TLS with HTTP/2 on the client-facing listener. Both HTTPS variants use the same generated certificate and load-test trust root. The mock origin uses loopback HTTP/1.1 in each run. Each proxy runs separately with one and four workers, 64 connections, and three five-second samples per workload and protocol.

[AWS comparison with the two-connection Rust default](./results-aed8ecf-2026-11-27/README.md) · [Earlier AWS comparison](./results-2026-11-27.md)

## Run

Use AWS credentials with EC2 and SSM public parameter access, Terraform 1.5 or later, and Python 3. Choose an existing AWS subnet with outbound Internet access in the region you configure. `revision` must be a published commit with the benchmark harness. The measured deployment used OpenTofu 1.11.7 through the `terraform` command on the workstation. The configuration was also validated with HashiCorp Terraform 1.13.5.

From the repository root, set the subnet and publish the revision you want to test before starting the AWS run.

```sh
export AWS_PROFILE=default
export TF_VAR_region=eu-west-3
export TF_VAR_subnet_id=subnet-xxxxxxxx
export TF_VAR_revision="$(git rev-parse HEAD)"

terraform -chdir=bench/aws init
terraform -chdir=bench/aws apply
python3 bench/aws/fetch.py --wait --output bench/results.json
terraform -chdir=bench/aws destroy
```

The bootstrap compiles both Rust binaries on the Speedis instance with `RUSTFLAGS="-C target-cpu=native" cargo build --release --locked --bins`. It validates both compiler fingerprints and records the binary hashes. Results and progress are read from the EC2 serial console by the fetch command.

The instances automatically terminate after 45 minutes. Destroy the Terraform configuration after retrieving results to remove the security groups, their rules, and the launch template.

## Rust Redis connection sweep

Set `TF_VAR_benchmark=redis-connections` before applying and destroying the configuration. This runs Speedis with four Tokio workers and 1, 2, and 4 Redis read connections per origin. It measures warm hits over all three client protocols, verifies the physical socket count with Redis, and records Redis command time and main-thread CPU. The default `comparison` mode runs the original JavaScript and Rust comparison.

[redis-rs 1.8.3 results](./redis-connections-2026-11-27.md) · [redis-rs 0.32.7 results](./redis-connections-0.32.7-2026-11-27.md)
