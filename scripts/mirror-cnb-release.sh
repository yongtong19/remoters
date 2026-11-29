#!/usr/bin/env bash
set +x
set -euo pipefail

# Mirrors a GitHub Release (git branch/tag, release metadata, and release assets)
# to CNB.cool via the CNB OpenAPI (https://api.cnb.cool).
#
# Usage:
#   CNB_TOKEN=... ./scripts/mirror-cnb-release.sh v0.2.1
#   ./scripts/mirror-cnb-release.sh v0.2.1 --token-file /path/to/token
#
# Security:
#   - Tokens are never printed or passed on command-line arguments.
#   - Git authentication uses GIT_CONFIG_* environment variables (http.extraheader).
#   - HTTP authentication uses temporary 0600 curl config files.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

GITHUB_REPO="${GITHUB_REPO:-yongtong19/remoters}"
CNB_REPO="${CNB_REPO:-yongtong.me/remote.rs}"
CNB_API_BASE="${CNB_API_BASE:-https://api.cnb.cool}"
CNB_HOST="${CNB_HOST:-cnb.cool}"
CNB_GIT_USER="${CNB_GIT_USER:-cnb}"
SYNC_BRANCH="${CNB_SYNC_BRANCH:-main}"
TOKEN_FILE="${CNB_TOKEN_FILE:-}"
ASSETS_DIR=""
TAG=""
SKIP_GIT=0
SKIP_ASSETS=0
FORCE_ASSETS=0

usage() {
  cat <<EOF
Usage: $(basename "$0") <tag> [options]

Mirrors a GitHub Release to CNB.cool:
  1. Syncs git branch (${SYNC_BRANCH}) and tag (<tag>) to https://${CNB_HOST}/${CNB_REPO}.git
  2. Creates or updates the matching release on ${CNB_API_BASE}/${CNB_REPO}/-/releases
  3. Uploads all release assets via CNB pre-signed URLs + upload confirmation (permanent TTL)

Options:
  --tag TAG               Release tag to mirror (same as positional <tag>)
  --github-repo OWNER/R   Source GitHub repo (default: ${GITHUB_REPO})
  --cnb-repo ORG/R        Target CNB repo slug (default: ${CNB_REPO})
  --cnb-api URL           CNB OpenAPI base URL (default: ${CNB_API_BASE})
  --cnb-host HOST         CNB web/git host (default: ${CNB_HOST})
  --branch BRANCH         Git branch to sync alongside tag (default: ${SYNC_BRANCH})
  --assets-dir DIR        Upload assets from local directory instead of downloading from GitHub
  --token-file PATH       Read CNB token from file if CNB_TOKEN env var is unset
  --skip-git              Skip pushing git branch and tag to CNB
  --skip-assets           Skip uploading release assets
  --force-assets          Re-upload assets even if a matching file already exists on CNB
  -h, --help              Show this help

Environment:
  CNB_TOKEN               CNB Personal Access Token (requires repo-code:rw and repo-release:rw)
  GITHUB_TOKEN            Optional GitHub token for GitHub API rate limits / private repos
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --tag) TAG="${2:?--tag requires a value}"; shift ;;
    --github-repo) GITHUB_REPO="${2:?--github-repo requires a value}"; shift ;;
    --cnb-repo) CNB_REPO="${2:?--cnb-repo requires a value}"; shift ;;
    --cnb-api) CNB_API_BASE="${2:?--cnb-api requires a value}"; shift ;;
    --cnb-host) CNB_HOST="${2:?--cnb-host requires a value}"; shift ;;
    --branch) SYNC_BRANCH="${2:?--branch requires a value}"; shift ;;
    --assets-dir) ASSETS_DIR="${2:?--assets-dir requires a value}"; shift ;;
    --token-file) TOKEN_FILE="${2:?--token-file requires a value}"; shift ;;
    --skip-git) SKIP_GIT=1 ;;
    --skip-assets) SKIP_ASSETS=1 ;;
    --force-assets) FORCE_ASSETS=1 ;;
    -h|--help) usage; exit 0 ;;
    -*) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    *)
      if [ -z "${TAG}" ]; then
        TAG="$1"
      else
        echo "Unexpected positional argument: $1" >&2
        usage >&2
        exit 2
      fi
      ;;
  esac
  shift
done

if [ -z "${TAG}" ]; then
  echo "Error: release tag is required." >&2
  usage >&2
  exit 2
fi

for cmd in curl git python3; do
  if ! command -v "${cmd}" >/dev/null 2>&1; then
    echo "Error: required tool '${cmd}' is not installed." >&2
    exit 1
  fi
done

if [ -z "${CNB_TOKEN:-}" ] && [ -n "${TOKEN_FILE}" ]; then
  if [ ! -r "${TOKEN_FILE}" ]; then
    echo "Error: token file is not readable: ${TOKEN_FILE}" >&2
    exit 1
  fi
  CNB_TOKEN="$(tr -d '[:space:]' < "${TOKEN_FILE}")"
fi

CNB_TOKEN="$(printf '%s' "${CNB_TOKEN:-}" | tr -d '[:space:]')"
if [ -z "${CNB_TOKEN}" ]; then
  echo "Error: CNB_TOKEN is not set (set CNB_TOKEN env var or pass --token-file)." >&2
  exit 1
fi

# Strip trailing slash on CNB_API_BASE if present.
CNB_API_BASE="${CNB_API_BASE%/}"

WORK_DIR="$(mktemp -d)"
chmod 700 "${WORK_DIR}"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT

# Prepare curl config files with 0600 permissions so tokens never appear in argv.
CNB_CURL_CFG="${WORK_DIR}/cnb.curl"
GH_CURL_CFG="${WORK_DIR}/gh.curl"
touch "${CNB_CURL_CFG}" "${GH_CURL_CFG}"
chmod 600 "${CNB_CURL_CFG}" "${GH_CURL_CFG}"

# If GITHUB_TOKEN is unset and gh CLI is authenticated, reuse its token silently for rate limits.
if [ -z "${GITHUB_TOKEN:-}" ] && command -v gh >/dev/null 2>&1; then
  GITHUB_TOKEN="$(gh auth token 2>/dev/null || true)"
fi
GITHUB_TOKEN="$(printf '%s' "${GITHUB_TOKEN:-}" | tr -d '[:space:]')"

CNB_TOKEN_ENV="${CNB_TOKEN}" GITHUB_TOKEN_ENV="${GITHUB_TOKEN}" \
  python3 - "${CNB_CURL_CFG}" "${GH_CURL_CFG}" <<'PY'
import json, os, sys

cnb_cfg, gh_cfg = sys.argv[1], sys.argv[2]
cnb_tok = os.environ.get("CNB_TOKEN_ENV", "")
gh_tok = os.environ.get("GITHUB_TOKEN_ENV", "")

with open(cnb_cfg, "w", encoding="utf-8") as f:
    f.write(f"header = {json.dumps('Authorization: Bearer ' + cnb_tok)}\n")
    f.write('header = "Accept: application/vnd.cnb.api+json"\n')

with open(gh_cfg, "w", encoding="utf-8") as f:
    f.write('header = "Accept: application/vnd.github+json"\n')
    f.write('header = "X-GitHub-Api-Version: 2022-11-28"\n')
    if gh_tok:
        f.write(f"header = {json.dumps('Authorization: Bearer ' + gh_tok)}\n")
PY

echo "==> Mirroring ${GITHUB_REPO} release ${TAG} -> https://${CNB_HOST}/${CNB_REPO}"

# ---------------------------------------------------------------------------
# 1. Sync git branch and tag to CNB.cool
# ---------------------------------------------------------------------------
if [ "${SKIP_GIT}" -eq 0 ]; then
  echo "==> Syncing git branch '${SYNC_BRANCH}' and tag '${TAG}' to https://${CNB_HOST}/${CNB_REPO}.git"

  CNB_AUTH_B64="$(printf '%s:%s' "${CNB_GIT_USER}" "${CNB_TOKEN}" | base64 | tr -d '\r\n')"

  (
    cd "${REPO_ROOT}"
    if git remote get-url origin >/dev/null 2>&1; then
      git fetch --no-tags origin "refs/heads/${SYNC_BRANCH}:refs/remotes/origin/${SYNC_BRANCH}" >/dev/null 2>&1 || true
      git fetch origin "refs/tags/${TAG}:refs/tags/${TAG}" --force >/dev/null 2>&1 || true
    fi

    PUSH_REFS=()
    if git rev-parse --verify "refs/remotes/origin/${SYNC_BRANCH}" >/dev/null 2>&1; then
      PUSH_REFS+=("refs/remotes/origin/${SYNC_BRANCH}:refs/heads/${SYNC_BRANCH}")
    elif git rev-parse --verify "refs/heads/${SYNC_BRANCH}" >/dev/null 2>&1; then
      PUSH_REFS+=("refs/heads/${SYNC_BRANCH}:refs/heads/${SYNC_BRANCH}")
    else
      echo "Warning: branch '${SYNC_BRANCH}' not found locally or on origin; syncing tag only." >&2
    fi

    if ! git rev-parse --verify "refs/tags/${TAG}" >/dev/null 2>&1; then
      echo "Error: git tag '${TAG}' not found locally or on origin." >&2
      exit 1
    fi
    PUSH_REFS+=("refs/tags/${TAG}:refs/tags/${TAG}")

    GIT_TERMINAL_PROMPT=0 \
    GIT_CONFIG_COUNT=2 \
    GIT_CONFIG_KEY_0="http.https://${CNB_HOST}/.extraheader" \
    GIT_CONFIG_VALUE_0="Authorization: Basic ${CNB_AUTH_B64}" \
    GIT_CONFIG_KEY_1="credential.helper" \
    GIT_CONFIG_VALUE_1="" \
      git push "https://${CNB_HOST}/${CNB_REPO}.git" "${PUSH_REFS[@]}"
  )
else
  echo "==> Skipping git sync (--skip-git)"
fi

# ---------------------------------------------------------------------------
# 2. Fetch GitHub Release metadata
# ---------------------------------------------------------------------------
GH_RELEASE_JSON="${WORK_DIR}/gh-release.json"
GH_LATEST_JSON="${WORK_DIR}/gh-latest.json"

echo "==> Fetching GitHub Release metadata for ${TAG}..."
GH_STATUS="$(curl -sS -K "${GH_CURL_CFG}" -o "${GH_RELEASE_JSON}" -w '%{http_code}' \
  "https://api.github.com/repos/${GITHUB_REPO}/releases/tags/${TAG}")"
if [ "${GH_STATUS}" != "200" ]; then
  echo "Error: failed to fetch GitHub Release '${TAG}' (HTTP ${GH_STATUS})." >&2
  cat "${GH_RELEASE_JSON}" >&2 || true
  exit 1
fi

GH_LATEST_STATUS="$(curl -sS -K "${GH_CURL_CFG}" -o "${GH_LATEST_JSON}" -w '%{http_code}' \
  "https://api.github.com/repos/${GITHUB_REPO}/releases/latest" || true)"
if [ "${GH_LATEST_STATUS}" != "200" ]; then
  printf '{}' > "${GH_LATEST_JSON}"
fi

# ---------------------------------------------------------------------------
# 3. Create or update CNB Release
# ---------------------------------------------------------------------------
CNB_RELEASE_JSON="${WORK_DIR}/cnb-release.json"
CNB_PAYLOAD_JSON="${WORK_DIR}/cnb-payload.json"

TAG_URL_ENCODED="$(python3 -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1], safe=""))' "${TAG}")"

CNB_GET_STATUS="$(curl -sS -K "${CNB_CURL_CFG}" -o "${CNB_RELEASE_JSON}" -w '%{http_code}' \
  "${CNB_API_BASE}/${CNB_REPO}/-/releases/tags/${TAG_URL_ENCODED}")"

python3 - "${GH_RELEASE_JSON}" "${GH_LATEST_JSON}" "${CNB_PAYLOAD_JSON}" "${CNB_GET_STATUS}" "${SYNC_BRANCH}" <<'PY'
import json, sys

gh_rel_path, gh_latest_path, out_path, get_status, default_branch = sys.argv[1:6]
with open(gh_rel_path, encoding="utf-8") as f:
    gh = json.load(f)
with open(gh_latest_path, encoding="utf-8") as f:
    latest = json.load(f)

tag_name = gh["tag_name"]
name = gh.get("name") or f"Remote.rs {tag_name}"
body = gh.get("body") or ""
draft = bool(gh.get("draft", False))
prerelease = bool(gh.get("prerelease", False))
target_commitish = gh.get("target_commitish") or default_branch

latest_tag = latest.get("tag_name")
if draft or prerelease:
    make_latest = "false"
elif latest_tag and latest_tag == tag_name:
    make_latest = "true"
elif not latest_tag:
    make_latest = "legacy"
else:
    make_latest = "false"

if get_status == "200":
    payload = {
        "name": name,
        "body": body,
        "draft": draft,
        "prerelease": prerelease,
        "make_latest": make_latest,
    }
else:
    payload = {
        "tag_name": tag_name,
        "target_commitish": target_commitish,
        "name": name,
        "body": body,
        "draft": draft,
        "prerelease": prerelease,
        "make_latest": make_latest,
    }

with open(out_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, ensure_ascii=False)
PY

if [ "${CNB_GET_STATUS}" = "200" ]; then
  CNB_RELEASE_ID="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "${CNB_RELEASE_JSON}")"
  echo "==> Updating existing CNB Release ${TAG} (id=${CNB_RELEASE_ID})..."
  PATCH_OUT="${WORK_DIR}/cnb-patch.json"
  PATCH_STATUS="$(curl -sS -K "${CNB_CURL_CFG}" -X PATCH \
    -H "Content-Type: application/json" \
    --data-binary "@${CNB_PAYLOAD_JSON}" \
    -o "${PATCH_OUT}" -w '%{http_code}' \
    "${CNB_API_BASE}/${CNB_REPO}/-/releases/${CNB_RELEASE_ID}")"
  if [ "${PATCH_STATUS}" != "200" ] && [ "${PATCH_STATUS}" != "204" ]; then
    echo "Error: failed to update CNB release ${CNB_RELEASE_ID} (HTTP ${PATCH_STATUS})." >&2
    cat "${PATCH_OUT}" >&2 || true
    exit 1
  fi
elif [ "${CNB_GET_STATUS}" = "404" ]; then
  echo "==> Creating CNB Release ${TAG}..."
  CREATE_STATUS="$(curl -sS -K "${CNB_CURL_CFG}" -X POST \
    -H "Content-Type: application/json" \
    --data-binary "@${CNB_PAYLOAD_JSON}" \
    -o "${CNB_RELEASE_JSON}" -w '%{http_code}' \
    "${CNB_API_BASE}/${CNB_REPO}/-/releases")"
  if [ "${CREATE_STATUS}" != "201" ] && [ "${CREATE_STATUS}" != "200" ]; then
    echo "Error: failed to create CNB release '${TAG}' (HTTP ${CREATE_STATUS})." >&2
    cat "${CNB_RELEASE_JSON}" >&2 || true
    exit 1
  fi
  CNB_RELEASE_ID="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "${CNB_RELEASE_JSON}")"
  echo "    Created CNB Release id=${CNB_RELEASE_ID}"
else
  echo "Error: unexpected HTTP ${CNB_GET_STATUS} checking CNB release '${TAG}'." >&2
  cat "${CNB_RELEASE_JSON}" >&2 || true
  exit 1
fi

# Refresh CNB release JSON to get authoritative existing assets list.
REFRESH_STATUS="$(curl -sS -K "${CNB_CURL_CFG}" -o "${CNB_RELEASE_JSON}" -w '%{http_code}' \
  "${CNB_API_BASE}/${CNB_REPO}/-/releases/${CNB_RELEASE_ID}")"
if [ "${REFRESH_STATUS}" != "200" ]; then
  echo "Error: failed to read CNB release ${CNB_RELEASE_ID} (HTTP ${REFRESH_STATUS})." >&2
  cat "${CNB_RELEASE_JSON}" >&2 || true
  exit 1
fi

# ---------------------------------------------------------------------------
# 4. Upload Release Assets
# ---------------------------------------------------------------------------
if [ "${SKIP_ASSETS}" -eq 1 ]; then
  echo "==> Skipping asset uploads (--skip-assets)"
  echo "==> Done: https://${CNB_HOST}/${CNB_REPO}/-/releases/tag/${TAG}"
  exit 0
fi

ASSET_PLAN="${WORK_DIR}/asset-plan.tsv"
DOWNLOAD_DIR="${WORK_DIR}/downloads"
mkdir -p "${DOWNLOAD_DIR}"

python3 - "${GH_RELEASE_JSON}" "${CNB_RELEASE_JSON}" "${ASSETS_DIR}" "${FORCE_ASSETS}" "${ASSET_PLAN}" <<'PY'
import hashlib, json, os, sys

gh_path, cnb_path, local_dir, force_str, out_path = sys.argv[1:6]
force = force_str == "1"

with open(gh_path, encoding="utf-8") as f:
    gh = json.load(f)
with open(cnb_path, encoding="utf-8") as f:
    cnb = json.load(f)

existing = {}
for a in cnb.get("assets") or []:
    existing[a["name"]] = a

def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()

def should_skip(name, size, expected_sha256):
    if force:
        return False
    # Always re-upload checksum manifests so updates (e.g. after macOS DMG upload) are guaranteed fresh.
    if name == "SHA256SUMS.txt" or name.endswith(".sha256"):
        return False
    cur = existing.get(name)
    if not cur:
        return False
    if int(cur.get("size") or -1) != int(size):
        return False
    cnb_algo = (cur.get("hash_algo") or "").lower().replace("-", "")
    cnb_hash = (cur.get("hash_value") or "").lower()
    if expected_sha256 and cnb_algo == "sha256" and cnb_hash:
        return cnb_hash == expected_sha256.lower()
    return True

rows = []
if local_dir:
    for entry in sorted(os.listdir(local_dir)):
        full = os.path.join(local_dir, entry)
        if not os.path.isfile(full):
            continue
        size = os.path.getsize(full)
        digest = sha256_file(full)
        action = "skip" if should_skip(entry, size, digest) else "local"
        rows.append((action, entry, str(size), full))
else:
    for asset in sorted(gh.get("assets") or [], key=lambda x: x["name"]):
        name = asset["name"]
        size = int(asset["size"])
        url = asset["browser_download_url"]
        digest = asset.get("digest") or ""
        if digest.startswith("sha256:"):
            digest = digest[len("sha256:"):]
        else:
            digest = ""
        action = "skip" if should_skip(name, size, digest) else "download"
        rows.append((action, name, str(size), url))

with open(out_path, "w", encoding="utf-8") as f:
    for r in rows:
        f.write("\t".join(r) + "\n")
PY

UPLOADED_COUNT=0
SKIPPED_COUNT=0

while IFS=$'\t' read -r ACTION ASSET_NAME ASSET_SIZE ASSET_SRC; do
  [ -n "${ACTION}" ] || continue

  if [ "${ACTION}" = "skip" ]; then
    echo "    [skip] ${ASSET_NAME} (${ASSET_SIZE} bytes, already up-to-date on CNB)"
    SKIPPED_COUNT=$((SKIPPED_COUNT + 1))
    continue
  fi

  if [ "${ACTION}" = "local" ]; then
    LOCAL_FILE="${ASSET_SRC}"
  else
    LOCAL_FILE="${DOWNLOAD_DIR}/${ASSET_NAME}"
    echo "    [download] ${ASSET_NAME} (${ASSET_SIZE} bytes)..."
    curl -sS --fail --location --retry 3 --retry-delay 2 \
      -o "${LOCAL_FILE}" \
      "${ASSET_SRC}"
  fi

  ACTUAL_SIZE="$(python3 -c 'import os, sys; print(os.path.getsize(sys.argv[1]))' "${LOCAL_FILE}")"
  if [ "${ACTUAL_SIZE}" != "${ASSET_SIZE}" ]; then
    echo "Error: size mismatch for ${ASSET_NAME}: expected ${ASSET_SIZE}, got ${ACTUAL_SIZE}" >&2
    exit 1
  fi

  REQ_JSON="${WORK_DIR}/upload-req.json"
  RESP_JSON="${WORK_DIR}/upload-resp.json"
  python3 - "${ASSET_NAME}" "${ACTUAL_SIZE}" "${REQ_JSON}" <<'PY'
import json, sys
name, size, out_path = sys.argv[1], int(sys.argv[2]), sys.argv[3]
with open(out_path, "w", encoding="utf-8") as f:
    json.dump({"asset_name": name, "size": size, "overwrite": True, "ttl": 0}, f)
PY

  echo "    [upload] ${ASSET_NAME} (${ACTUAL_SIZE} bytes)..."
  URL_STATUS="$(curl -sS -K "${CNB_CURL_CFG}" -X POST \
    -H "Content-Type: application/json" \
    --data-binary "@${REQ_JSON}" \
    -o "${RESP_JSON}" -w '%{http_code}' \
    "${CNB_API_BASE}/${CNB_REPO}/-/releases/${CNB_RELEASE_ID}/asset-upload-url")"
  if [ "${URL_STATUS}" != "201" ] && [ "${URL_STATUS}" != "200" ]; then
    echo "Error: failed to get CNB upload URL for '${ASSET_NAME}' (HTTP ${URL_STATUS})." >&2
    cat "${RESP_JSON}" >&2 || true
    exit 1
  fi

  UPLOAD_URL="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["upload_url"])' "${RESP_JSON}")"
  VERIFY_URL="$(python3 - "${RESP_JSON}" "${CNB_API_BASE}" <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
v = data["verify_url"]
base = sys.argv[2].rstrip("/")
if v.startswith("/"):
    v = base + v
if "ttl=" not in v:
    sep = "&" if "?" in v else "?"
    v = f"{v}{sep}ttl=0"
print(v)
PY
)"

  PUT_OUT="${WORK_DIR}/put-out.txt"
  PUT_STATUS="$(curl -sS --retry 3 --retry-delay 2 \
    -X PUT \
    -H "Content-Type: application/octet-stream" \
    --upload-file "${LOCAL_FILE}" \
    -o "${PUT_OUT}" -w '%{http_code}' \
    "${UPLOAD_URL}")"
  if [ "${PUT_STATUS}" != "200" ] && [ "${PUT_STATUS}" != "201" ] && [ "${PUT_STATUS}" != "204" ]; then
    echo "Error: pre-signed PUT upload failed for '${ASSET_NAME}' (HTTP ${PUT_STATUS})." >&2
    cat "${PUT_OUT}" >&2 || true
    exit 1
  fi

  CONFIRM_OUT="${WORK_DIR}/confirm-out.txt"
  CONFIRM_STATUS="$(curl -sS -K "${CNB_CURL_CFG}" -X POST \
    -o "${CONFIRM_OUT}" -w '%{http_code}' \
    "${VERIFY_URL}")"
  if [ "${CONFIRM_STATUS}" != "200" ] && [ "${CONFIRM_STATUS}" != "201" ] && [ "${CONFIRM_STATUS}" != "204" ]; then
    echo "Error: upload confirmation failed for '${ASSET_NAME}' (HTTP ${CONFIRM_STATUS})." >&2
    cat "${CONFIRM_OUT}" >&2 || true
    exit 1
  fi

  if [ "${ACTION}" = "download" ]; then
    rm -f "${LOCAL_FILE}"
  fi
  UPLOADED_COUNT=$((UPLOADED_COUNT + 1))
done < "${ASSET_PLAN}"

echo "==> Mirrored ${TAG} to https://${CNB_HOST}/${CNB_REPO}/-/releases/tag/${TAG} (uploaded=${UPLOADED_COUNT}, skipped=${SKIPPED_COUNT})"
