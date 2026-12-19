# One-time setup, applied by hand with admin credentials: lets the Deploy
# workflow (.github/workflows/deploy.yml) get AWS credentials through OIDC.
#
# The role updates what the main module already created (both Lambda functions, which run
# the same zip). It cannot create or delete resources, nor change the API, and it only reads IAM and the skills bucket configuration:
# with IAM write access, a deploy could give itself any permission.

data "aws_caller_identity" "current" {}

locals {
  account_id    = data.aws_caller_identity.current.account_id
  function_arn  = "arn:aws:lambda:${var.region}:${local.account_id}:function:${var.function_name}"
  function_role = "arn:aws:iam::${local.account_id}:role/${var.function_name}-role"
  log_group_arn = "arn:aws:logs:${var.region}:${local.account_id}:log-group:/aws/lambda/${var.function_name}"
  # The authorizer function of terraform/api.tf runs the same zip.
  authorizer_arn      = "${local.function_arn}-authorizer"
  authorizer_log_arn  = "${local.log_group_arn}-authorizer"
  function_role_names = [local.function_role, "arn:aws:iam::${local.account_id}:role/${var.function_name}-authorizer-role"]
  skills_bucket       = coalesce(var.skills_bucket, "${var.function_name}-skills-${local.account_id}")
  # Secret names in terraform/main.tf. Secrets Manager ends each ARN with "-" and six random characters.
  secret_arns = [
    for name in ["bearer-token", "bundle-signing-key"] :
    "arn:aws:secretsmanager:${var.region}:${local.account_id}:secret:${var.function_name}/${name}-??????"
  ]
  # key of the s3 backend in terraform/versions.tf
  state_arn = "arn:aws:s3:::${var.state_bucket}/skills-server/terraform.tfstate"
}

resource "aws_iam_openid_connect_provider" "github" {
  url            = "https://token.actions.githubusercontent.com"
  client_id_list = ["sts.amazonaws.com"]
}

data "aws_iam_policy_document" "assume" {
  statement {
    actions = ["sts:AssumeRoleWithWebIdentity"]
    principals {
      type        = "Federated"
      identifiers = [aws_iam_openid_connect_provider.github.arn]
    }
    condition {
      test     = "StringEquals"
      variable = "token.actions.githubusercontent.com:aud"
      values   = ["sts.amazonaws.com"]
    }
    # Only jobs in the "production" environment, which needs approval.
    condition {
      test     = "StringEquals"
      variable = "token.actions.githubusercontent.com:sub"
      values   = ["${var.github_subject_prefix}:environment:production"]
    }
  }
}

resource "aws_iam_role" "deploy" {
  name               = "${var.function_name}-deploy"
  assume_role_policy = data.aws_iam_policy_document.assume.json
}

data "aws_iam_policy_document" "deploy" {
  statement {
    sid       = "StateList"
    actions   = ["s3:ListBucket"]
    resources = ["arn:aws:s3:::${var.state_bucket}"]
  }
  statement {
    sid       = "State"
    actions   = ["s3:GetObject", "s3:PutObject"]
    resources = [local.state_arn]
  }
  statement {
    sid       = "StateLock"
    actions   = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"]
    resources = ["${local.state_arn}.tflock"]
  }
  statement {
    sid = "Function"
    actions = [
      "lambda:Get*",
      "lambda:List*",
      "lambda:UpdateFunctionCode",
      "lambda:UpdateFunctionConfiguration",
      "lambda:PutFunctionConcurrency",
      "lambda:DeleteFunctionConcurrency",
      "lambda:TagResource",
      "lambda:UntagResource",
    ]
    resources = [local.function_arn, local.authorizer_arn]
  }
  statement {
    sid       = "WebAdapterLayer"
    actions   = ["lambda:GetLayerVersion"]
    resources = ["arn:aws:lambda:${var.region}:753240598075:layer:LambdaAdapterLayerArm64:*"]
  }
  statement {
    sid = "FunctionRoleRead"
    actions = [
      "iam:GetRole",
      "iam:GetRolePolicy",
      "iam:ListRolePolicies",
      "iam:ListAttachedRolePolicies",
    ]
    resources = local.function_role_names
  }
  statement {
    sid       = "FunctionRolePass"
    actions   = ["iam:PassRole"]
    resources = local.function_role_names
    condition {
      test     = "StringEquals"
      variable = "iam:PassedToService"
      values   = ["lambda.amazonaws.com"]
    }
  }
  statement {
    sid       = "LogGroupList"
    actions   = ["logs:DescribeLogGroups"]
    resources = ["*"]
  }
  statement {
    sid = "LogGroup"
    actions = [
      "logs:ListTagsForResource",
      "logs:PutRetentionPolicy",
      "logs:TagResource",
      "logs:UntagResource",
    ]
    resources = [
      local.log_group_arn, "${local.log_group_arn}:*",
      local.authorizer_log_arn, "${local.authorizer_log_arn}:*",
    ]
  }
  # What the Terraform refresh reads of the API. A change to the API needs admin credentials.
  statement {
    sid     = "ApiRead"
    actions = ["apigateway:GET"]
    resources = [
      "arn:aws:apigateway:${var.region}::/restapis",
      "arn:aws:apigateway:${var.region}::/restapis/*",
      "arn:aws:apigateway:${var.region}::/domainnames",
      "arn:aws:apigateway:${var.region}::/domainnames/*",
    ]
  }
  # Only used when domain_name and route53_zone_id are set.
  statement {
    sid = "DnsRead"
    actions = [
      "route53:GetHostedZone",
      "route53:ListResourceRecordSets",
      "route53:ListTagsForResource",
    ]
    resources = ["arn:aws:route53:::hostedzone/*"]
  }
  statement {
    sid = "SkillsBucketRead"
    actions = [
      "s3:GetAccelerateConfiguration",
      "s3:GetBucket*",
      "s3:GetEncryptionConfiguration",
      "s3:GetLifecycleConfiguration",
      "s3:GetReplicationConfiguration",
      "s3:ListBucket",
      "s3:ListTagsForResource",
    ]
    resources = ["arn:aws:s3:::${local.skills_bucket}"]
  }
  # What the Terraform refresh calls. It never reads the values, and neither can
  # this role. A rotation needs admin credentials.
  statement {
    sid = "SecretsMetadata"
    actions = [
      "secretsmanager:DescribeSecret",
      "secretsmanager:GetResourcePolicy",
      "secretsmanager:ListSecretVersionIds",
    ]
    resources = local.secret_arns
  }
}

resource "aws_iam_role_policy" "deploy" {
  name   = "deploy"
  role   = aws_iam_role.deploy.id
  policy = data.aws_iam_policy_document.deploy.json
}

# --- GitLab skills publisher (optional) -------------------------------------------
# Lets a GitLab pipeline upload the skills tarball, or with skills_prefix sync
# every skill set tarball under the prefix. Created only when gitlab_project is
# set.

resource "aws_iam_openid_connect_provider" "gitlab" {
  count          = var.gitlab_project == null ? 0 : 1
  url            = "https://gitlab.com"
  client_id_list = ["sts.amazonaws.com"]
}

data "aws_iam_policy_document" "gitlab_assume" {
  count = var.gitlab_project == null ? 0 : 1
  statement {
    actions = ["sts:AssumeRoleWithWebIdentity"]
    principals {
      type        = "Federated"
      identifiers = [aws_iam_openid_connect_provider.gitlab[0].arn]
    }
    condition {
      test     = "StringEquals"
      variable = "gitlab.com:aud"
      values   = ["sts.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "gitlab.com:sub"
      values   = ["project_path:${var.gitlab_project}:ref_type:branch:ref:main"]
    }
  }
}

resource "aws_iam_role" "gitlab_publish" {
  count = var.gitlab_project == null ? 0 : 1
  # A new name replaces the role and changes the ARN that GitLab uses.
  name               = "gitlab-skills-s3-upload"
  assume_role_policy = data.aws_iam_policy_document.gitlab_assume[0].json
}

data "aws_iam_policy_document" "gitlab_publish" {
  count = var.gitlab_project == null ? 0 : 1
  statement {
    actions = var.skills_prefix == null ? ["s3:PutObject"] : ["s3:PutObject", "s3:DeleteObject"]
    resources = [var.skills_prefix == null ?
      "arn:aws:s3:::${local.skills_bucket}/skills.tar.gz" :
      "arn:aws:s3:::${local.skills_bucket}/${var.skills_prefix}*.tar.gz"
    ]
  }
  # To find the tarballs of skill sets that no longer exist, e.g. aws s3 sync --delete.
  dynamic "statement" {
    for_each = var.skills_prefix == null ? [] : [1]
    content {
      actions   = ["s3:ListBucket"]
      resources = ["arn:aws:s3:::${local.skills_bucket}"]
      condition {
        test     = "StringLike"
        variable = "s3:prefix"
        values   = ["${var.skills_prefix}*"]
      }
    }
  }
}

resource "aws_iam_role_policy" "gitlab_publish" {
  count  = var.gitlab_project == null ? 0 : 1
  name   = "skills-upload"
  role   = aws_iam_role.gitlab_publish[0].id
  policy = data.aws_iam_policy_document.gitlab_publish[0].json
}
