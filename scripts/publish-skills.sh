#!/usr/bin/env bash
# Upload a skills folder as one tar.gz to S3 (S3 mode). Running Lambdas pick it
# up within SKILLS_REFRESH_SECS; new instances get it on cold start.
#   scripts/publish-skills.sh [dir=skills] [s3-uri=terraform output skills_s3_uri]
set -euo pipefail

cd "$(dirname "$0")/.."
DIR=${1:-skills}
URI=${2:-$(terraform -chdir=terraform output -raw skills_s3_uri)}
[[ $URI == s3://* ]] || { echo "not an s3:// URI: $URI (is skills_source = \"s3\"?)" >&2; exit 1; }
[[ -d $DIR ]] || { echo "no such directory: $DIR" >&2; exit 1; }

tar -czf - -C "$DIR" . | aws s3 cp - "$URI" --content-type application/gzip
echo "published $DIR → $URI"
