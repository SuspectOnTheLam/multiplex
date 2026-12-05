# DS-C-tiny: a small deterministic TypeScript repo (stand-in for DS-C1/DS-C2 in
# smoke runs): make-tiny-repo.py DIR [--files 400] [--seed 1]
# Writes src/<area>/<Name>.ts files of 40..160 lines plus docs/*.md, one commit.
import argparse, os, random, subprocess
ap = argparse.ArgumentParser()
ap.add_argument("dir"); ap.add_argument("--files", type=int, default=400); ap.add_argument("--seed", type=int, default=1)
a = ap.parse_args()
rng = random.Random(a.seed)
areas = ["editor", "workbench", "platform", "base", "server", "terminal", "search", "git", "debug", "notebook"]
nouns = ["Service", "Model", "Controller", "Provider", "Registry", "Widget", "Handler", "Store", "Client", "View"]
adjs = ["Text", "Config", "Session", "Command", "Decoration", "Keybinding", "Extension", "Workspace", "Marker", "Folder"]
os.makedirs(a.dir, exist_ok=True)
names = set()
for i in range(a.files):
    area = rng.choice(areas)
    name = rng.choice(adjs) + rng.choice(adjs) + rng.choice(nouns)
    while (area, name) in names: name += str(rng.randrange(10))
    names.add((area, name))
    p = os.path.join(a.dir, "src", area, name + ".ts"); os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w") as f:
        f.write(f"import {{ Disposable }} from '../base/lifecycle';\n\nexport class {name} extends Disposable {{\n")
        for j in range(rng.randint(40, 160)):
            f.write(f"  private readonly field{j} = {rng.randrange(1 << 20)}; // {rng.choice(adjs).lower()} {rng.choice(nouns).lower()}\n")
        f.write("}\n")
os.makedirs(os.path.join(a.dir, "docs"), exist_ok=True)
for k in range(20):
    open(os.path.join(a.dir, "docs", f"guide-{k:02d}.md"), "w").write(f"# Guide {k}\n\n" + "Lorem ipsum dolor sit amet.\n" * 40)
env = {**os.environ, "GIT_AUTHOR_NAME": "bench", "GIT_AUTHOR_EMAIL": "bench@example.invalid", "GIT_COMMITTER_NAME": "bench",
       "GIT_COMMITTER_EMAIL": "bench@example.invalid", "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z", "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z"}
subprocess.run(["git", "init", "-q", "--initial-branch=main", a.dir], check=True)
subprocess.run(["git", "-C", a.dir, "add", "-A"], check=True)
subprocess.run(["git", "-C", a.dir, "commit", "-q", "-m", "tiny repo"], check=True, env=env)
print(a.files, "files ->", a.dir)
