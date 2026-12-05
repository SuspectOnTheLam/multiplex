# DS-D PTY payloads: gen-pty.py OUTDIR [name:kind:MiB ...]
#   kind "text": base64 of seeded PRNG bytes in 76-column lines (p1)
#   kind "ansi": SGR-heavy colored log lines (p2)
# Default set: p1.txt 256 MiB, p2.ansi 64 MiB, p1-small.txt 8 MiB, p2-small.ansi 4 MiB.
# (p3 = `yes | head -c 1G` is streamed live; nothing to generate.)
import base64, os, random, sys

def text(path, size, seed=1):
    rng = random.Random(seed)
    with open(path, "wb") as f:
        written = 0
        while written < size:
            enc = base64.b64encode(rng.randbytes(57 * 4096))
            chunk = (b"\n".join(enc[i:i + 76] for i in range(0, len(enc), 76)) + b"\n")[: size - written]
            f.write(chunk); written += len(chunk)

def ansi(path, size, seed=2):
    rng = random.Random(seed)
    words = ["INFO", "WARN", "ERROR", "DEBUG", "request", "handled", "in", "ms", "cache", "miss", "hit", "user", "session", "retry", "ok"]
    with open(path, "wb") as f:
        written = 0; n = 0
        while written < size:
            parts = []
            for _ in range(rng.randint(6, 14)):
                fg = rng.choice([31, 32, 33, 34, 35, 36, 37, 90, 91, 92, 93, 94, 95, 96])
                attr = rng.choice(["", "1;", "2;", "3;", "4;"])
                bg = rng.choice(["", f";{rng.choice([40, 41, 42, 43, 44, 45, 46, 47])}"])
                parts.append(f"\x1b[{attr}{fg}{bg}m{rng.choice(words)}\x1b[0m")
            line = (f"\x1b[38;5;{rng.randrange(256)}m{n:09d}\x1b[0m " + " ".join(parts) + "\r\n").encode()[: size - written]
            f.write(line); written += len(line); n += 1

out = sys.argv[1]; os.makedirs(out, exist_ok=True)
specs = sys.argv[2:] or ["p1.txt:text:256", "p2.ansi:ansi:64", "p1-small.txt:text:8", "p2-small.ansi:ansi:4"]
for s in specs:
    name, kind, mib = s.split(":")
    (text if kind == "text" else ansi)(os.path.join(out, name), int(float(mib) * (1 << 20)))
    print(name, os.path.getsize(os.path.join(out, name)))
