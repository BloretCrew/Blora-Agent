#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
action="${root}/github/action.yml"
workdir="$(mktemp -d)"
cleanup() {
  rm -rf "${workdir}"
}
trap cleanup EXIT

python3 - "${action}" <<'PY'
import sys
from pathlib import Path
import yaml

doc = yaml.safe_load(Path(sys.argv[1]).read_text(encoding='utf-8'))
steps = doc['runs']['steps']
install = next(step for step in steps if step.get('name') == 'Install Blora')
run = install['run']
markers = [
    'windows-x86_64',
    'SHA256SUMS.txt',
    'BLORA_CHECKSUM_INPUT',
    'installed_version',
    'archive_ext=zip',
    'unzip -q -o',
    'Expand-Archive',
]
for marker in markers:
    if marker not in run:
        raise SystemExit(f'Install Blora step is missing {marker}')
print('action yaml contract passed')
PY

export RUNNER_TEMP="${workdir}/runner"
mkdir -p "${RUNNER_TEMP}"
export GITHUB_PATH="${workdir}/github_path"
: > "${GITHUB_PATH}"
export PATH="${workdir}:${PATH}:${workdir}/path"

payload="${workdir}/payload"
mkdir -p "${payload}"
printf '#!/bin/sh\necho fake\n' > "${payload}/blora"
chmod +x "${payload}/blora"
tar -czf "${workdir}/blora-1.2.3-linux-x86_64.tar.gz" -C "${payload}" blora
digest="$(sha256sum "${workdir}/blora-1.2.3-linux-x86_64.tar.gz" | awk '{print $1}')"
printf '%s  %s\n' "${digest}" "blora-1.2.3-linux-x86_64.tar.gz" > "${workdir}/SHA256SUMS.txt"

windows_payload="${workdir}/windows-payload"
mkdir -p "${windows_payload}"
printf '#!/bin/sh\necho fake windows\n' > "${windows_payload}/blora.exe"
chmod +x "${windows_payload}/blora.exe"
(cd "${windows_payload}" && zip -q "${workdir}/blora-1.2.3-windows-x86_64.zip" blora.exe)
windows_digest="$(sha256sum "${workdir}/blora-1.2.3-windows-x86_64.zip" | awk '{print $1}')"
printf '%s  %s\n' "${windows_digest}" "blora-1.2.3-windows-x86_64.zip" >> "${workdir}/SHA256SUMS.txt"

cat > "${workdir}/curl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
fixture_dir="${FAKE_GITHUB_FIXTURE:?}"
out=""
url=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    -H) shift 2 ;;
    -*) shift ;;
    *) url="$1"; shift ;;
  esac
done
if [ "${url}" = "https://api.github.com/repos/bloret-crew/blora-agent/releases?per_page=1" ]; then
  printf '[{"tag_name":"v1.2.3"}]\n'
  exit 0
fi
case "${url}" in
  *blora-1.2.3-linux-x86_64.tar.gz) cp "${fixture_dir}/blora-1.2.3-linux-x86_64.tar.gz" "${out}" ;;
  *blora-1.2.3-windows-x86_64.zip) cp "${fixture_dir}/blora-1.2.3-windows-x86_64.zip" "${out}" ;;
  *SHA256SUMS.txt) cp "${fixture_dir}/SHA256SUMS.txt" "${out}" ;;
  *) echo "unexpected curl ${url}" >&2; exit 1 ;;
esac
EOF
chmod +x "${workdir}/curl"

script="$(python3 - "${action}" <<'PY'
import sys
from pathlib import Path
import yaml

doc = yaml.safe_load(Path(sys.argv[1]).read_text(encoding='utf-8'))
install = next(step for step in doc['runs']['steps'] if step.get('name') == 'Install Blora')
script = install['run']
print(script)
PY
)"

run_install() {
  BLORA_VERSION_INPUT="${1-1.2.3}" \
    BLORA_CHECKSUM_INPUT="" \
    FAKE_GITHUB_FIXTURE="${FAKE_GITHUB_FIXTURE:-${workdir}}" \
    bash -c "${script}"
}

run_install
test "-x" "${RUNNER_TEMP}/blora-1.2.3-linux-x86_64/blora"
grep -Fx "${RUNNER_TEMP}/blora-1.2.3-linux-x86_64" "${GITHUB_PATH}"

unset BLORA_VERSION_INPUT
run_install ""
test -x "${RUNNER_TEMP}/blora-1.2.3-linux-x86_64/blora"

mkdir -p "${workdir}/badpath"
printf '#!/usr/bin/env bash\necho blora 9.9.9\n' > "${workdir}/badpath/blora"
chmod +x "${workdir}/badpath/blora"
PATH="${workdir}/badpath:${PATH}" run_install
test "-x" "${RUNNER_TEMP}/blora-1.2.3-linux-x86_64/blora"

mkdir -p "${workdir}/matchpath" "${workdir}/windows-uname"
printf '#!/usr/bin/env bash\necho blora 9.9.9\n' > "${workdir}/matchpath/blora"
chmod +x "${workdir}/matchpath/blora"
printf '#!/usr/bin/env bash\nif [ "$1" = "-s" ]; then echo MINGW64_NT-10.0-19045-x86_64; else echo x86_64; fi\n' > "${workdir}/windows-uname/uname"
chmod +x "${workdir}/windows-uname/uname"
PATH="${workdir}/windows-uname:${workdir}/matchpath:${PATH}" run_install
test "-x" "${RUNNER_TEMP}/blora-1.2.3-windows-x86_64/blora.exe"

tampered_dir="${workdir}/tampered"
mkdir -p "${tampered_dir}"
cp "${workdir}/blora-1.2.3-linux-x86_64.tar.gz" "${tampered_dir}/blora-1.2.3-linux-x86_64.tar.gz"
printf 'x' >> "${tampered_dir}/blora-1.2.3-linux-x86_64.tar.gz"
cp "${workdir}/SHA256SUMS.txt" "${tampered_dir}/SHA256SUMS.txt"
if FAKE_GITHUB_FIXTURE="${tampered_dir}" run_install 2>/dev/null; then
  echo 'checksum verification unexpectedly passed' >&2
  exit 1
fi

echo 'github action install checks passed'
