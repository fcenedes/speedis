variable "region" {
  description = "AWS region containing the benchmark subnet."
  type        = string
  default     = "eu-west-3"
}

variable "benchmark" {
  description = "Benchmark to run on the Speedis host."
  type        = string
  default     = "comparison"

  validation {
    condition     = contains(["comparison", "redis-connections"], var.benchmark)
    error_message = "Use comparison or redis-connections."
  }
}

variable "revision" {
  description = "Published Speedis Git commit to compile on the benchmark host."
  type        = string

  validation {
    condition     = can(regex("^[0-9a-f]{40}$", var.revision))
    error_message = "Use a full lowercase Git commit SHA."
  }
}

variable "subnet_id" {
  description = "Existing subnet with IPv4 Internet egress and room for two EC2 instances."
  type        = string

  validation {
    condition     = can(regex("^subnet-[0-9a-f]+$", var.subnet_id))
    error_message = "Use a valid AWS subnet ID."
  }
}

variable "redis_instance_type" {
  description = "x86-64 Nitro instance type for the dedicated RedisJSON host."
  type        = string
  default     = "c7i.xlarge"
}

variable "speedis_instance_type" {
  description = "x86-64 Nitro instance type for Speedis, the mock origin, and the load generator."
  type        = string
  default     = "c7i.2xlarge"
}
