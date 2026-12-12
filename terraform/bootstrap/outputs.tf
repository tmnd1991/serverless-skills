output "deploy_role_arn" {
  description = "Value of the AWS_DEPLOY_ROLE_ARN variable in the GitHub environment \"production\"."
  value       = aws_iam_role.deploy.arn
}
