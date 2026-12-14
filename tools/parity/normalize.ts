// What a parity record's code hash reads of a covered file: the code, not its comments, layout or
// lint settings. A doc-comment fix in panel config.rs went unmade because it would stale the record
// (Dec 14, F73). Strings are kept byte for byte: a changed log line or path is a changed program.
//
//   .rs .ts .js .mjs .cjs  comments (`//`, `/* */`, Rust's nested `/* */` and doc comments) out,
//                          whitespace out (one space kept only between two word characters);
//                          string and char literals kept. In TS a comment starts only after
//                          whitespace or at a line start, so a regex like /https?:\/\// is code.
//   .toml                  `#` comments out, `[lints*]`, `[workspace.lints*]` and `[*.metadata*]` tables out
//   anything else          CRLF folded, whitespace runs folded

const C_LIKE = /\.(rs|ts|tsx|js|mjs|cjs)$/;

const WORD = /[A-Za-z0-9_]/;
const NOT_WORD_SPACE = / (?=[^A-Za-z0-9_])|(?<=[^A-Za-z0-9_]) /g;
/** Where a comment or literal may start; everything between is code, folded with native regex. */
const SPECIAL_RS = /\/\/|\/\*|\bb?r#*"|"|'/g;
const SPECIAL_TS = /\/\/|\/\*|["'`]/g;
const CHAR_RS = /'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'/y;
const QUOTED: Record<string, RegExp> = { '"': /"(?:[^"\\]|\\[\s\S])*"?/y, "'": /'(?:[^'\\]|\\[\s\S])*'?/y, "`": /`(?:[^`\\]|\\[\s\S])*`?/y };

/** Comments and whitespace out (one space between two word characters), literals kept. Scans from
 *  one possible comment or literal start to the next (1.4 MB of arkfix in ~100 ms). */
export function stripCLike(text: string, rust: boolean): string {
  let out = "";
  let space = false;
  const raw = (s: string) => {
    if (space && WORD.test(out.at(-1) ?? "") && WORD.test(s[0]!)) out += " ";
    space = false;
    out += s;
  };
  const code = (chunk: string) => {
    const norm = chunk.replace(/\s+/g, " ");
    if (norm.startsWith(" ")) space = true;
    const core = norm.trim().replace(NOT_WORD_SPACE, "");
    if (core) raw(core);
    if (norm.length > 1 && norm.endsWith(" ")) space = true;
  };
  const re = new RegExp(rust ? SPECIAL_RS : SPECIAL_TS);
  let i = 0;
  for (let m = re.exec(text); m; m = re.exec(text)) {
    const at = m.index;
    const tok = m[0];
    let end: number;
    let literal = true;
    if (tok === "//" || tok === "/*") {
      // TS: a regex literal holds `//` and `/*` (/https?:\/\//), so a comment needs whitespace before it.
      if (!rust && at > 0 && !/\s/.test(text[at - 1]!)) continue;
      literal = false;
      if (tok === "//") {
        const nl = text.indexOf("\n", at);
        end = nl < 0 ? text.length : nl;
      } else {
        // Rust block comments nest; TS ones do not.
        let depth = 1;
        end = at + 2;
        while (end < text.length && depth) {
          if (rust && text.startsWith("/*", end)) (depth++, (end += 2));
          else if (text.startsWith("*/", end)) (depth--, (end += 2));
          else end++;
        }
      }
    } else if (tok.endsWith('"') && tok.length > 1) {
      // Rust raw string: r"..", r#".."#, br#".."#.
      const close = `"${"#".repeat(tok.length - tok.indexOf("r") - 2)}`;
      const c = text.indexOf(close, at + tok.length);
      end = c < 0 ? text.length : c + close.length;
    } else if (rust && tok === "'") {
      // A char literal ('a', '\n', '"') is copied whole; a lifetime ('a, 'static) is code.
      CHAR_RS.lastIndex = at;
      const c = CHAR_RS.exec(text);
      if (!c) continue;
      end = at + c[0].length;
    } else {
      const q = QUOTED[tok]!;
      q.lastIndex = at;
      end = at + q.exec(text)![0].length;
    }
    code(text.slice(i, at));
    if (literal) raw(text.slice(at, end));
    else space = true;
    i = end;
    re.lastIndex = end;
  }
  code(text.slice(i));
  return out;
}

/** TOML tables that change how a crate is linted or described, never what it builds. */
const TOML_SKIP = /^\[\[?\s*(lints|workspace\.lints|[\w.-]*metadata)([.\]\s])/;

export function stripToml(text: string): string {
  const keep: string[] = [];
  let skipping = false;
  for (const raw of text.split(/\r?\n/)) {
    const line = stripTomlComment(raw).trim();
    if (!line) continue;
    if (line.startsWith("[")) skipping = TOML_SKIP.test(line);
    if (!skipping) keep.push(line.replace(/\s+/g, " "));
  }
  return keep.join("\n");
}

/** A `#` outside a quoted string starts a comment. */
function stripTomlComment(line: string): string {
  let q: string | null = null;
  for (let i = 0; i < line.length; i++) {
    const c = line[i]!;
    if (q) {
      if (c === "\\" && q === '"') i++;
      else if (c === q) q = null;
    } else if (c === '"' || c === "'") q = c;
    else if (c === "#") return line.slice(0, i);
  }
  return line;
}

/** The text a covered file contributes to the code hash (version 2). */
export function normalizeSource(path: string, text: string): string {
  const t = text.replace(/\r\n/g, "\n");
  if (C_LIKE.test(path)) return stripCLike(t, path.endsWith(".rs"));
  if (path.endsWith(".toml")) return stripToml(t);
  return t.replace(/[ \t]+/g, " ").replace(/\s*\n\s*/g, "\n").trim();
}
