output "redis_instance_id" {
  description = "EC2 instance ID for the RedisJSON host."
  value       = aws_instance.redis.id
}

output "region" {
  description = "AWS region for retrieving both instance consoles."
  value       = var.region
}

output "speedis_instance_id" {
  description = "EC2 instance ID for retrieving benchmark progress and results."
  value       = aws_instance.speedis.id
}
