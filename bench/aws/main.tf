data "aws_subnet" "benchmark" {
  id = var.subnet_id
}

data "aws_ssm_parameter" "ami" {
  name = "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-x86_64"
}

locals {
  tags = {
    owner     = "florent_cenedese"
    project   = "speedis-benchmark"
    managedBy = "terraform"
  }

  roles = toset(["speedis", "redis"])
}

resource "aws_security_group" "host" {
  for_each = local.roles

  name_prefix = "speedis-benchmark-${each.key}-"
  description = "Temporary Speedis benchmark ${each.key} host"
  vpc_id      = data.aws_subnet.benchmark.vpc_id

  tags = {
    Name = "speedis-benchmark-${each.key}"
  }
}

resource "aws_vpc_security_group_egress_rule" "downloads" {
  for_each = local.roles

  security_group_id = aws_security_group.host[each.key].id
  description       = "HTTPS for OS packages and benchmark dependencies"
  cidr_ipv4         = "0.0.0.0/0"
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
}

resource "aws_vpc_security_group_ingress_rule" "redis" {
  security_group_id            = aws_security_group.host["redis"].id
  referenced_security_group_id = aws_security_group.host["speedis"].id
  description                  = "Redis from the Speedis benchmark host"
  ip_protocol                  = "tcp"
  from_port                    = 6379
  to_port                      = 6379
}

resource "aws_vpc_security_group_egress_rule" "redis" {
  security_group_id            = aws_security_group.host["speedis"].id
  referenced_security_group_id = aws_security_group.host["redis"].id
  description                  = "Private connection to benchmark Redis"
  ip_protocol                  = "tcp"
  from_port                    = 6379
  to_port                      = 6379
}

resource "aws_launch_template" "benchmark" {
  name_prefix                          = "speedis-benchmark-"
  instance_initiated_shutdown_behavior = "terminate"

  metadata_options {
    http_endpoint               = "enabled"
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
  }

  dynamic "tag_specifications" {
    for_each = toset(["network-interface", "volume"])

    content {
      resource_type = tag_specifications.value
      tags          = local.tags
    }
  }

  tags = {
    Name = "speedis-benchmark"
  }
}

resource "aws_instance" "redis" {
  ami                         = data.aws_ssm_parameter.ami.insecure_value
  instance_type               = var.redis_instance_type
  subnet_id                   = var.subnet_id
  associate_public_ip_address = true
  vpc_security_group_ids      = [aws_security_group.host["redis"].id]
  user_data                   = file("${path.module}/redis.sh")
  user_data_replace_on_change = true

  launch_template {
    id      = aws_launch_template.benchmark.id
    version = aws_launch_template.benchmark.latest_version
  }

  root_block_device {
    encrypted             = true
    volume_type           = "gp3"
    volume_size           = 12
    delete_on_termination = true
  }

  tags = {
    Name = "speedis-benchmark-redis"
  }

  depends_on = [aws_vpc_security_group_egress_rule.downloads, aws_vpc_security_group_ingress_rule.redis]
}

resource "aws_instance" "speedis" {
  ami                         = data.aws_ssm_parameter.ami.insecure_value
  instance_type               = var.speedis_instance_type
  subnet_id                   = var.subnet_id
  associate_public_ip_address = true
  vpc_security_group_ids      = [aws_security_group.host["speedis"].id]
  user_data_replace_on_change = true
  user_data = templatefile("${path.module}/speedis.sh.tftpl", {
    revision            = var.revision
    redis_address       = aws_instance.redis.private_ip
    redis_instance_type = var.redis_instance_type
    instance_type       = var.speedis_instance_type
    region              = var.region
    ami                 = data.aws_ssm_parameter.ami.insecure_value
    benchmark           = var.benchmark
  })

  launch_template {
    id      = aws_launch_template.benchmark.id
    version = aws_launch_template.benchmark.latest_version
  }

  root_block_device {
    encrypted             = true
    volume_type           = "gp3"
    volume_size           = 25
    delete_on_termination = true
  }

  tags = {
    Name = "speedis-benchmark-app"
  }

  depends_on = [aws_vpc_security_group_egress_rule.downloads, aws_vpc_security_group_egress_rule.redis]
}
