function rooted(glob: string): string {
  const trimmed = glob.trim().replace(/^\.\//, "");
  const bare = trimmed.replace(/\/+$/, "");
  const pattern = trimmed.endsWith("/") ? `${bare}/**` : trimmed;
  return bare.includes("/") ? pattern.replace(/^\/+/, "") : `**/${pattern}`;
}

function escapeChar(char: string): string {
  return /[.+^$()|\\/]/.test(char) ? `\\${char}` : char;
}

export function globToRegExpSource(glob: string): string {
  let source = "";
  let braceDepth = 0;
  for (let index = 0; index < glob.length; index += 1) {
    const char = glob.charAt(index);
    if (char === "*") {
      if (glob.charAt(index + 1) === "*") {
        const slash = glob.charAt(index + 2) === "/";
        source += slash ? "(?:.*/)?" : ".*";
        index += slash ? 2 : 1;
      } else {
        source += "[^/]*";
      }
    } else if (char === "?") {
      source += "[^/]";
    } else if (char === "[") {
      const close = glob.indexOf("]", index + 1);
      if (close === -1) {
        source += "\\[";
      } else {
        const body = glob.slice(index + 1, close).replace(/\\/g, "\\\\");
        source += `[${body.startsWith("!") ? `^${body.slice(1)}` : body}]`;
        index = close;
      }
    } else if (char === "{") {
      braceDepth += 1;
      source += "(?:";
    } else if (char === "}" && braceDepth > 0) {
      braceDepth -= 1;
      source += ")";
    } else if (char === "," && braceDepth > 0) {
      source += "|";
    } else {
      source += escapeChar(char);
    }
  }
  return source + ")".repeat(braceDepth);
}

export function compileGlob(glob: string): RegExp {
  const pattern = rooted(glob);
  try {
    return new RegExp(`^${globToRegExpSource(pattern)}$`);
  } catch {
    return /(?!)/;
  }
}

export interface PathFilter {
  includes(path: string): boolean;
  excludesDirectory(path: string): boolean;
}

export function createPathFilter(
  include: readonly string[],
  exclude: readonly string[],
): PathFilter {
  const includes = include.map(compileGlob);
  const excludes = exclude.map(compileGlob);
  const excluded = (path: string) => excludes.some((glob) => glob.test(path));
  return {
    includes(path) {
      if (includes.length > 0 && !includes.some((glob) => glob.test(path))) {
        return false;
      }
      if (excluded(path)) return false;
      let slash = path.indexOf("/");
      while (slash !== -1) {
        if (excluded(path.slice(0, slash))) return false;
        slash = path.indexOf("/", slash + 1);
      }
      return true;
    },
    excludesDirectory(path) {
      return excluded(path);
    },
  };
}

export function gitPathspecs(
  include: readonly string[],
  exclude: readonly string[],
): string[] {
  const included = include.map((glob) => `:(glob)${rooted(glob)}`);
  const excluded = exclude.flatMap((glob) => {
    const pattern = rooted(glob);
    return pattern.endsWith("/**")
      ? [`:(exclude,glob)${pattern}`]
      : [`:(exclude,glob)${pattern}`, `:(exclude,glob)${pattern}/**`];
  });
  return [...(included.length === 0 ? ["."] : included), ...excluded];
}

export function ripgrepGlobArgs(
  include: readonly string[],
  exclude: readonly string[],
): string[] {
  return [
    ...include.flatMap((glob) => ["--glob", rooted(glob)]),
    ...exclude.flatMap((glob) => ["--glob", `!${rooted(glob)}`]),
  ];
}
