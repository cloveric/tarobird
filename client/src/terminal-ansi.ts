export interface AnsiSegment {
  text: string;
  color?: string;
  background?: string;
  bold?: boolean;
  dim?: boolean;
}

interface TextStyle {
  color?: string;
  background?: string;
  bold: boolean;
  dim: boolean;
}

interface StyledCell {
  ch: string;
  color?: string;
  background?: string;
  bold: boolean;
  dim: boolean;
}

/** The sixteen named colours follow the App's theme (terminal.css). In a light theme "white" is dark text and
 * every named background is pale, so any pair a program picks stays readable. */
const NAMES = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];
const foreground = (index: number) => `var(--ansi-${index < 8 ? "" : "bright-"}${NAMES[index % 8]})`;
const background = (index: number) => `var(--ansi-on-${index < 8 ? "" : "bright-"}${NAMES[index % 8]})`;

function clampByte(n: number): number {
  if (!Number.isFinite(n)) return 0;
  return Math.max(0, Math.min(255, Math.round(n)));
}

function colorFrom256(index: number, named = foreground): string | undefined {
  if (!Number.isInteger(index) || index < 0 || index > 255) return undefined;
  if (index < 16) return named(index);
  if (index < 232) {
    const offset = index - 16;
    const r = Math.floor(offset / 36);
    const g = Math.floor((offset % 36) / 6);
    const b = offset % 6;
    const toChannel = (v: number) => (v === 0 ? 0 : 55 + v * 40);
    return `rgb(${toChannel(r)}, ${toChannel(g)}, ${toChannel(b)})`;
  }
  const gray = 8 + (index - 232) * 10;
  return `rgb(${gray}, ${gray}, ${gray})`;
}

function applySgr(rawParams: string, style: TextStyle): void {
  const tokens = rawParams === "" ? ["0"] : rawParams.split(";");
  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i] ?? "";
    if (token.includes(":")) {
      // ITU T.416 colon-delimited extended color: 38:5:n, 38:2:r:g:b, 38:2::r:g:b (and 48:...)
      const parts = token.split(":");
      const head = Number(parts[0] || "0");
      const mode = Number(parts[1] || "0");
      if (head === 38 || head === 48) {
        let resolved: string | undefined;
        if (mode === 5 && parts.length >= 3) {
          resolved = colorFrom256(Number(parts[2]), head === 38 ? foreground : background);
        } else if (mode === 2) {
          const offset = parts.length >= 6 ? 3 : 2;
          if (parts.length >= offset + 3) {
            resolved = `rgb(${clampByte(Number(parts[offset]))}, ${clampByte(Number(parts[offset + 1]))}, ${clampByte(Number(parts[offset + 2]))})`;
          }
        }
        if (resolved) {
          if (head === 38) style.color = resolved;
          else style.background = resolved;
        }
      }
      continue;
    }

    const code = token === "" ? 0 : Number(token);
    if (!Number.isFinite(code)) continue;
    if (code === 0) {
      style.color = undefined;
      style.background = undefined;
      style.bold = false;
      style.dim = false;
    } else if (code === 1) {
      style.bold = true;
    } else if (code === 2) {
      style.dim = true;
    } else if (code === 22) {
      style.bold = false;
      style.dim = false;
    } else if (code === 39) {
      style.color = undefined;
    } else if (code === 49) {
      style.background = undefined;
    } else if (code === 38 || code === 48) {
      const mode = Number(tokens[i + 1]);
      if (mode === 5 && i + 2 < tokens.length) {
        const resolved = colorFrom256(Number(tokens[i + 2]), code === 38 ? foreground : background);
        if (resolved) {
          if (code === 38) style.color = resolved;
          else style.background = resolved;
        }
        i += 2;
      } else if (mode === 2 && i + 4 < tokens.length) {
        const r = clampByte(Number(tokens[i + 2]));
        const g = clampByte(Number(tokens[i + 3]));
        const b = clampByte(Number(tokens[i + 4]));
        const resolved = `rgb(${r}, ${g}, ${b})`;
        if (code === 38) style.color = resolved;
        else style.background = resolved;
        i += 4;
      } else if (mode === 5 || mode === 2) {
        // Incomplete extended sequence at end of SGR; stop parsing remaining args as standalone codes.
        break;
      }
    } else if (code >= 30 && code <= 37 || code >= 90 && code <= 97) {
      style.color = foreground(code >= 90 ? code - 82 : code - 30);
    } else if (code >= 40 && code <= 47 || code >= 100 && code <= 107) {
      style.background = background(code >= 100 ? code - 92 : code - 40);
    }
  }
}

/** Not a real escape code: the App notes the terminal's width in the output each time it changes, because a shell
 * draws a long command line for the width it had at that moment. */
export const terminalWidthMark = (cols: number) => `\x1b[!${cols}t`;
const WIDTH_MARK = /\x1b\[!(\d+)t/g;

/** Add output to a buffer, dropping the oldest part but never the width that applies to what is left. */
export function appendTerminalOutput(buffer: string, output: string, limit = 120_000): string {
  const joined = buffer + output;
  if (joined.length <= limit) return joined;
  return clearTerminalOutput(joined.slice(0, -limit)) + joined.slice(-limit);
}

/** Empty a buffer; the shell goes on at the same width. */
export const clearTerminalOutput = (buffer: string) => buffer.match(WIDTH_MARK)?.at(-1) ?? "";

const ZERO_WIDTH = /^[\p{Mn}\p{Me}\p{Cf}]$/u;
const DOUBLE_WIDTH = /^(?:[\u1100-\u115f\u2e80-\u303e\u3041-\ua4cf\uac00-\ud7a3\uf900-\ufaff\ufe30-\ufe6f\uff00-\uff60\uffe0-\uffe6\u{20000}-\u{3fffd}]|\p{Emoji_Presentation})$/u;
const columnsOf = (ch: string) => ch < "\u0300" ? 1 : ZERO_WIDTH.test(ch) ? 0 : DOUBLE_WIDTH.test(ch) ? 2 : 1;

/**
 * Parse ANSI SGR (16-color, 256-color, 24-bit truecolor) sequences, handle
 * clear-screen, line-erase, iterative backspaces, and carriage-return overwrites,
 * and strip unsupported OSC/DCS/CSI/charset/keypad escape codes safely.
 */
export function parseAnsiOutput(raw: string): AnsiSegment[] {
  // Handle full clear-screen / reset sequences by keeping content after the last full clear
  const clear2J = raw.lastIndexOf("\x1b[2J");
  const clearReset = raw.lastIndexOf("\x1bc");
  const clearIdx = Math.max(clear2J, clearReset);
  const sliced = clearIdx >= 0
    ? raw.slice(clearIdx + (clearIdx === clearReset ? 2 : 4)).replace(/^(?:\x1b\[(?:1;1|;)?H)+/, "")
    : raw;
  let cols = clearIdx >= 0 ? Number([...raw.slice(0, clearIdx).matchAll(WIDTH_MARK)].at(-1)?.[1] ?? 0) : 0;

  // Strip OSC (\x1b]...\x07 or \x1b]...\x1b\\), DCS/SOS/PM/APC (\x1b[PX^_]...\x1b\\),
  // charset designations (\x1b(B, \x1b)0, etc.), and standalone 2-byte ESC controls (\x1b=, \x1b>, etc.).
  const cleaned = sliced
    .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, "")
    .replace(/\x1b[PX^_][\s\S]*?(?:\x1b\\|\x07)/g, "")
    .replace(/\x1b[()*+][0-9A-Za-z]/g, "")
    .replace(/\x1b[=>78DEMHNZc]/g, "")
    .replace(/\r\n/g, "\n");

  const style: TextStyle = { bold: false, dim: false };
  const lines: StyledCell[][] = [[]];
  let currentLine = lines[0]!;
  let cursor = 0;

  // One line may cover several rows of the terminal: column c of row r is cell r * cols + c. A double-width
  // character is followed by an empty cell. After the last column the cursor waits there until the next character.
  let waiting = false;
  const blank = (ch = " "): StyledCell => ({ ch, bold: false, dim: false });
  const position = () => waiting ? cursor - 1 : cursor;
  const rowStart = () => cols ? Math.floor(position() / cols) * cols : 0;
  const moveTo = (next: number) => { cursor = next; waiting = false; };

  const writeText = (text: string) => {
    for (const ch of text) {
      if (ch === "\n") {
        const nextRow = rowStart() + cols;
        if (cols && nextRow < currentLine.length) {
          moveTo(nextRow);
          continue;
        }
        currentLine = [];
        lines.push(currentLine);
        moveTo(0);
      } else if (ch === "\r") {
        moveTo(rowStart());
      } else if (ch === "\x08") {
        if (waiting) {
          moveTo(cursor - 2);
        } else if (cursor > rowStart()) {
          if (cursor === currentLine.length) {
            currentLine.pop();
          }
          cursor -= 1;
        }
      } else if (ch === "\x07") {
        // Ignore terminal bell
      } else {
        const width = columnsOf(ch);
        const previous = currentLine[cursor - 1]?.ch ? currentLine[cursor - 1] : currentLine[cursor - 2];
        if (width === 0) {
          if (previous) previous.ch += ch;
          continue;
        }
        while (currentLine.length < cursor) currentLine.push(blank());
        if (cols && width === 2 && cursor % cols === cols - 1) currentLine[cursor++] = blank("");
        currentLine[cursor] = {
          ch,
          ...(style.color ? { color: style.color } : {}),
          ...(style.background ? { background: style.background } : {}),
          bold: style.bold,
          dim: style.dim,
        };
        if (width === 2) currentLine[cursor + 1] = { ...currentLine[cursor]!, ch: "" };
        cursor += width;
        if (ch === "\t" && cols) {
          while (cursor % 8 && cursor % cols !== cols - 1) {
            currentLine[cursor] ??= blank("");
            cursor += 1;
          }
        }
        waiting = cols > 0 && cursor % cols === 0;
      }
    }
  };

  // Match CSI sequences including private mode prefixes (?, >, !, =) and colon sub-parameters
  const csiRegex = /\x1b\[([0-9;:?<=>!]*)([@A-Za-z`~])/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = csiRegex.exec(cleaned)) !== null) {
    if (match.index > lastIndex) {
      writeText(cleaned.slice(lastIndex, match.index));
    }
    lastIndex = csiRegex.lastIndex;
    const params = match[1] ?? "";
    const finalByte = match[2]!;
    if (finalByte === "t" && params.startsWith("!")) {
      cols = Number(params.slice(1)) || 0;
      waiting = false;
    } else if (finalByte === "m" && !/[?<=>!]/.test(params)) {
      applySgr(params, style);
    } else if (finalByte === "K" && !/[?<=>!]/.test(params)) {
      const mode = params === "" ? 0 : Number(params);
      const start = rowStart();
      const end = cols ? start + cols : currentLine.length;
      const erase = (from: number, to: number) => {
        if (to >= currentLine.length) currentLine.length = Math.min(currentLine.length, from);
        else for (let i = from; i < to; i++) currentLine[i] = blank();
      };
      if (mode === 0) {
        erase(position(), end);
      } else if (mode === 1) {
        for (let i = start; i < Math.min(cursor, currentLine.length); i++) currentLine[i] = blank();
      } else if (mode === 2) {
        erase(start, end);
        moveTo(start);
      }
    } else if (/^[GDCAB]$/.test(finalByte) && !/[?<=>!]/.test(params)) {
      const count = Math.max(1, Number(params || "1"));
      if (!Number.isFinite(count)) continue;
      const start = rowStart();
      const lastColumn = cols ? start + cols - 1 : Infinity;
      if (finalByte === "G") moveTo(Math.min(lastColumn, start + count - 1));
      else if (finalByte === "D") moveTo(Math.max(start, position() - count));
      else if (finalByte === "C") moveTo(Math.min(lastColumn, position() + count));
      else {
        // Up and down only inside one long line; rows of other lines stay as they were printed.
        const target = position() + (finalByte === "A" ? -count : count) * cols;
        if (cols && target >= 0 && target - target % cols < currentLine.length) moveTo(target);
      }
    }
  }
  if (lastIndex < cleaned.length) {
    writeText(cleaned.slice(lastIndex));
  }

  const segments: AnsiSegment[] = [];
  const pushCell = (cell: StyledCell) => {
    if (!cell.ch) return;
    const prev = segments[segments.length - 1];
    if (
      prev
      && prev.color === cell.color
      && prev.background === cell.background
      && Boolean(prev.bold) === cell.bold
      && Boolean(prev.dim) === cell.dim
    ) {
      prev.text += cell.ch;
    } else {
      segments.push({
        text: cell.ch,
        ...(cell.color ? { color: cell.color } : {}),
        ...(cell.background ? { background: cell.background } : {}),
        ...(cell.bold ? { bold: true } : {}),
        ...(cell.dim ? { dim: true } : {}),
      });
    }
  };

  for (let lineIndex = 0; lineIndex < lines.length; lineIndex++) {
    const line = lines[lineIndex]!;
    for (let i = 0; i < line.length; i++) {
      pushCell(line[i]!);
    }
    if (lineIndex < lines.length - 1) {
      const prev = segments[segments.length - 1];
      if (prev && !prev.color && !prev.background && !prev.bold && !prev.dim) {
        prev.text += "\n";
      } else {
        segments.push({ text: "\n" });
      }
    }
  }
  return segments;
}
