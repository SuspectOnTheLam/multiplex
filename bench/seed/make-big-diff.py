# DS-C3 big diff: make-big-diff.py REPO --files N --lines L --untracked U --binary B --seed S
# Deterministic edits: append " // bench-edit" to every 7th line of N tracked text
# files (at most L/N lines per file), picked by a seeded shuffle of `git ls-files`
# (files 1 KiB..256 KiB without NUL bytes), until L lines changed; add U untracked
# files of 100 lines under bench-untracked/; add B 1 MiB binary files.
import argparse, os, random, subprocess

ap = argparse.ArgumentParser()
ap.add_argument("repo"); ap.add_argument("--files", type=int, default=2000); ap.add_argument("--lines", type=int, default=50000)
ap.add_argument("--untracked", type=int, default=500); ap.add_argument("--binary", type=int, default=1); ap.add_argument("--seed", type=int, default=1)
ap.add_argument("--min-size", type=int, default=1024)
a = ap.parse_args()
rng = random.Random(a.seed)
files = sorted(f for f in subprocess.run(["git", "-C", a.repo, "ls-files", "-z"], capture_output=True).stdout.decode().split("\0") if f)
rng.shuffle(files)
changed_files = changed_lines = 0
per_file = max(1, a.lines // max(1, a.files))
for f in files:
    if changed_files >= a.files or changed_lines >= a.lines: break
    p = os.path.join(a.repo, f)
    try:
        st = os.lstat(p)
        if not (a.min_size <= st.st_size <= 262144) or os.path.islink(p): continue
        b = open(p, "rb").read()
        if b"\0" in b: continue
        t = b.decode("utf-8")
    except Exception: continue
    lines = t.split("\n"); n = 0
    for i in range(6, len(lines), 7):
        if changed_lines + n >= a.lines or n >= per_file: break
        lines[i] = lines[i] + " // bench-edit"; n += 1
    if n == 0: continue
    open(p, "w", encoding="utf-8").write("\n".join(lines))
    changed_files += 1; changed_lines += n
d = os.path.join(a.repo, "bench-untracked"); os.makedirs(d, exist_ok=True)
for k in range(a.untracked):
    with open(os.path.join(d, f"file-{k:04d}.ts"), "w") as fh:
        for j in range(100): fh.write(f"export const value_{k}_{j} = {rng.randrange(1 << 30)}; // untracked bench line\n")
for k in range(a.binary):
    with open(os.path.join(a.repo, f"bench-binary-{k}.bin"), "wb") as fh: fh.write(bytes(rng.getrandbits(8) for _ in range(1 << 20)))
print(f"changed {changed_files} files / {changed_lines} lines; {a.untracked} untracked; {a.binary} binary")
