terraform {
  required_version = ">= 1.10"

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 6.0"
    }
    archive = {
      source  = "hashicorp/archive"
      version = "~> 2.4"
    }
    random = {
      source  = "hashicorp/random"
      version = "~> 3.6"
    }
  }

  # Bucket and region come from the git-ignored s3.tfbackend (see s3.tfbackend.example):
  # terraform init -backend-config=s3.tfbackend
  # The bucket is created outside this module. The state holds the bearer token.
  backend "s3" {
    key          = "skills-server/terraform.tfstate"
    use_lockfile = true
    encrypt      = true
  }
}

provider "aws" {
  region = var.region

  default_tags {
    tags = var.tags
  }
}
