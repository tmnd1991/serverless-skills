terraform {
  required_version = ">= 1.10"

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 6.0"
    }
  }

  # Same bucket as the main module, other key. The deploy role cannot write this key.
  # terraform init -backend-config=../s3.tfbackend
  backend "s3" {
    key          = "skills-server/bootstrap.tfstate"
    use_lockfile = true
    encrypt      = true
  }
}

provider "aws" {
  region = var.region

  default_tags {
    tags = {
      project = "skills-server"
    }
  }
}
