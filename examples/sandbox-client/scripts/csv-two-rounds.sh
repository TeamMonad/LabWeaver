#!/usr/bin/env bash
# Real two-round workspace scenario. Requires built `lw`, jq and authenticated OAuth config.
set -euo pipefail
work=$(mktemp -d)
sandbox=''
cleanup() {
  if [[ -n "$sandbox" ]]; then lw sandbox delete "$sandbox" --wait; fi
  rm -rf -- "$work"
}
trap cleanup EXIT
project=()
if [[ -n "${LABWEAVER_PROJECT_ID:-}" ]]; then project=(--project "$LABWEAVER_PROJECT_ID"); fi
created=$(lw sandbox create --external-session "csv:$(date +%s)-$$" --profile ubuntu-24.04 --wait "${project[@]}")
sandbox=$(jq -er '.sandboxId' <<<"$created")
jq -e '.status == "ready"' <<<"$created" >/dev/null
printf 'date,category,value\n2026-01-01,A,2\n2026-01-02,A,\n2026-02-01,B,3\n2026-02-02,A,4\n' >"$work/input.csv"
lw files put "$sandbox" input.csv --file "$work/input.csv"
cat >"$work/round1.py" <<'PY'
import pandas as pd
import matplotlib
matplotlib.use('Agg')
import matplotlib.pyplot as plt
from pathlib import Path
frame = pd.read_csv('/workspace/input.csv').dropna(subset=['value'])
summary = frame.groupby('category')['value'].sum()
assert summary.to_dict() == {'A': 6, 'B': 3}
summary.to_csv('/workspace/summary.csv')
summary.plot.bar()
plt.tight_layout()
plt.savefig('/workspace/chart.png')
Path('/workspace/report.md').write_text('# Category report\n\nA=6, B=3\n\n![Chart](chart.png)\n')
print(summary.to_json())
PY
lw files put "$sandbox" round1.py --file "$work/round1.py"
first=$(lw exec --sandbox "$sandbox" --wait -- python /workspace/round1.py)
jq -e '.state == "succeeded" and .exitCode == 0' <<<"$first" >/dev/null
published=$(lw artifacts publish "$sandbox" summary.csv chart.png report.md)
while IFS=$'\t' read -r id name hash; do
  lw artifacts download "$id" --output "$work/$name"
  printf '%s  %s\n' "$hash" "$work/$name" | sha256sum --check
 done < <(jq -r '.items[] | [.artifactId,.name,.sha256] | @tsv' <<<"$published")
# Round two reads the original CSV and artifacts already in the same /workspace.
# It does not upload input.csv again.
second=$(lw exec --sandbox "$sandbox" --wait --shell 'python - <<'"'"'PY'"'"'
import pandas as pd
from pathlib import Path
from zipfile import ZipFile
frame = pd.read_csv("/workspace/input.csv").dropna(subset=["value"])
frame["month"] = pd.to_datetime(frame["date"]).dt.strftime("%Y-%m")
monthly = frame.groupby("month")["value"].sum()
assert monthly.to_dict() == {"2026-01": 2, "2026-02": 7}
monthly.to_csv("/workspace/monthly.csv")
Path("/workspace/monthly-report.md").write_text("# Month report\n\nJan=2, Feb=7\n")
paths = ["input.csv", "summary.csv", "chart.png", "report.md", "monthly.csv", "monthly-report.md"]
with ZipFile("/workspace/archive.zip", "w") as archive:
    for path in paths:
        archive.write("/workspace/" + path, path)
with ZipFile("/workspace/archive.zip") as archive:
    for path in paths:
        assert archive.read(path) == Path("/workspace/" + path).read_bytes()
print(monthly.to_json())
PY')
jq -e '.state == "succeeded" and .exitCode == 0' <<<"$second" >/dev/null
archive=$(lw artifacts publish "$sandbox" archive.zip monthly.csv monthly-report.md)
while IFS=$'\t' read -r id name hash; do
  lw artifacts download "$id" --output "$work/$name"
  printf '%s  %s\n' "$hash" "$work/$name" | sha256sum --check
 done < <(jq -r '.items[] | [.artifactId,.name,.sha256] | @tsv' <<<"$archive")
printf '%s\n' "$published" "$archive"
