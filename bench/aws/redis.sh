#!/bin/bash
set -Eeuo pipefail
exec > >(tee -a /var/log/speedis-bench-redis.log /dev/ttyS0) 2>&1
systemd-run --quiet --unit=speedis-redis-safety-stop --on-active=45m /sbin/poweroff
trap 'echo "SPEEDIS_REDIS_ERROR at line $LINENO"' ERR
dnf -q -y install docker
systemctl enable --now docker
token="$(curl --retry 4 --noproxy '*' -fsS -X PUT -H 'X-aws-ec2-metadata-token-ttl-seconds: 60' http://169.254.169.254/latest/api/token)"
private_ip="$(curl --retry 4 --noproxy '*' -fsS -H "X-aws-ec2-metadata-token: $token" http://169.254.169.254/latest/meta-data/local-ipv4)"
docker pull redis:8.4.3-alpine
docker run --name speedis-bench-redis --detach --restart=no --publish "$private_ip:6379:6379" redis:8.4.3-alpine redis-server --save '' --appendonly no --protected-mode no
for _ in {1..40}; do
    if [[ "$(docker exec speedis-bench-redis redis-cli --raw JSON.SET aws-readiness '$' '{}' 2>/dev/null)" == 'OK' ]]; then
        docker exec speedis-bench-redis redis-cli --raw UNLINK aws-readiness
        version="$(docker exec speedis-bench-redis redis-server --version)"
        image_id="$(docker inspect speedis-bench-redis --format '{{.Image}}')"
        printf 'SPEEDIS_REDIS_READY %s %s\n' "$image_id" "$version"
        exit 0
    fi
    sleep 0.5
done
exit 1
