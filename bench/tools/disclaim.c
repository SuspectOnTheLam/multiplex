// disclaim: exec a command as its own "responsible" process (same pid, via
// posix_spawn POSIX_SPAWN_SETEXEC + responsibility_spawnattrs_setdisclaim, the
// private libsystem call Chromium/LLDB use). Then WebKit XPC services and other
// processes the target starts are attributed to it (proctree --responsible),
// and TCC treats it as its own app instead of inheriting the caller's grants.
//   disclaim <path> [args...]
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <errno.h>
extern char **environ;
int responsibility_spawnattrs_setdisclaim(posix_spawnattr_t *attrs, int disclaim);
int main(int argc, char **argv) {
  if (argc < 2) { fprintf(stderr, "usage: disclaim <path> [args...]\n"); return 2; }
  posix_spawnattr_t a;
  posix_spawnattr_init(&a);
  posix_spawnattr_setflags(&a, POSIX_SPAWN_SETEXEC);
  int r = responsibility_spawnattrs_setdisclaim(&a, 1);
  if (r != 0) fprintf(stderr, "disclaim: setdisclaim failed: %d\n", r);
  pid_t pid;
  r = posix_spawn(&pid, argv[1], NULL, &a, argv + 1, environ);
  fprintf(stderr, "disclaim: posix_spawn %s: %s\n", argv[1], strerror(r));
  return 127;
}
