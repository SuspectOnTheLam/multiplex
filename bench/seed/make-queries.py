# Deterministic quick-open queries (M9a) from a repo's paths:
#   make-queries.py REPO OUT [--count 50] [--prefix src/] [--ext .ts]
import argparse, os, random, re, subprocess
ap = argparse.ArgumentParser()
ap.add_argument("repo"); ap.add_argument("out"); ap.add_argument("--count", type=int, default=50)
ap.add_argument("--prefix", default="src/"); ap.add_argument("--ext", default=".ts")
a = ap.parse_args()
files = sorted(f for f in subprocess.run(["git", "-C", a.repo, "ls-files"], capture_output=True, text=True).stdout.split("\n")
               if f.startswith(a.prefix) and f.endswith(a.ext))
rng = random.Random(1)
picked = rng.sample(files, min(len(files), 400))
def camel_abbrev(name):
    parts = re.findall(r"[A-Z]?[a-z0-9]+|[A-Z]+(?![a-z])", name)
    return "".join(p[:3] for p in parts)[:12].lower()
kinds = ["basename", "partial", "abbrev", "dir+name", "fuzzy"]
out = []
for f in picked:
    if len(out) >= a.count: break
    base = os.path.splitext(os.path.basename(f))[0]
    if len(base) < 6: continue
    k = kinds[len(out) % len(kinds)]
    if k == "basename": q = base
    elif k == "partial": q = base[: max(4, len(base) // 2)]
    elif k == "abbrev": q = camel_abbrev(base)
    elif k == "dir+name": q = os.path.basename(os.path.dirname(f)) + "/" + base[:6]
    else: q = "".join(c for j, c in enumerate(base) if j % 2 == 0)[:10]
    if len(q) < 3 or q in out: continue
    out.append(q)
os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
open(a.out, "w").write("\n".join(out) + "\n")
print(len(out), "queries ->", a.out)
