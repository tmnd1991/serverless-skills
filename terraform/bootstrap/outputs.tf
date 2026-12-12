output "deploy_role_arn" {
  description = "Value of the AWS_DEPLOY_ROLE_ARN variable in the GitHub environment \"production\"."
  value       = aws_iam_role.deploy.arn
}

output "gitlab_publish_role_arn" {
  description = "Value of the AWS_ROLE_ARN variable in the GitLab project (null when gitlab_project is unset)."
  value       = one(aws_iam_role.gitlab_publish[*].arn)
}
