/**
 * Markdown block model (SHARED CONTRACT, foundation). The data lane produces it
 * (./incremental.ts); the transcript lane renders it to React elements. Model text is untrusted:
 * raw HTML is NEVER rendered as HTML (`html` blocks/inlines are shown as text), links open in the
 * OS browser through `bridge.openExternal`, images only from attachment blob URLs.
 */

export type Inline =
  | { type: 'text'; text: string }
  | { type: 'strong'; children: Inline[] }
  | { type: 'em'; children: Inline[] }
  | { type: 'del'; children: Inline[] }
  /** Inline code span. */
  | { type: 'code'; text: string }
  | { type: 'link'; href: string; title: string | null; children: Inline[] }
  /** Markdown image. Remote images are not loaded (show alt text + link). */
  | { type: 'image'; src: string; alt: string; title: string | null }
  | { type: 'br' }
  /** Raw inline HTML, rendered as escaped text. */
  | { type: 'html'; text: string };

export type TableAlign = 'left' | 'center' | 'right' | null;

export interface ListItem {
  task: boolean;
  checked: boolean;
  blocks: Block[];
}

interface BlockBase {
  /** Stable React key: index of the block in the document ("b0", "b1", …; nested: "b3.1.0"). */
  key: string;
  /**
   * Final (committed) blocks never change again for this text; their objects keep identity across
   * `parseIncremental` calls, so memoized renderers skip them. Non-final = the live tail.
   */
  final: boolean;
  /** Markdown source of this block. */
  raw: string;
}

export type Block =
  | (BlockBase & { type: 'paragraph'; children: Inline[] })
  | (BlockBase & { type: 'heading'; depth: 1 | 2 | 3 | 4 | 5 | 6; children: Inline[] })
  | (BlockBase & { type: 'list'; ordered: boolean; start: number; loose: boolean; items: ListItem[] })
  | (BlockBase & {
      type: 'code';
      /** First word of the fence info string ("rust"), '' when none. */
      lang: string;
      /** Rest of the info string (often a file path: ```rust crates/x/files.rs). */
      meta: string;
      text: string;
      /** The closing fence arrived (or the block is final). Highlight only closed blocks. */
      closed: boolean;
    })
  | (BlockBase & { type: 'table'; align: TableAlign[]; header: Inline[][]; rows: Inline[][][] })
  | (BlockBase & { type: 'quote'; blocks: Block[] })
  | (BlockBase & { type: 'rule' })
  /** A raw HTML block, rendered as escaped text. */
  | (BlockBase & { type: 'html'; text: string });

export type BlockType = Block['type'];

/** Opaque incremental parser state; pass the previous result's `state` back in. */
export interface MarkdownState {
  /** @internal */ src: string;
  /** @internal */ stableLen: number;
  /** @internal */ stable: Block[];
  /** @internal Length of the prefix of `src` known to contain no link reference definition. */
  defFree?: number;
}

export interface ParseResult {
  blocks: Block[];
  state: MarkdownState;
}

export interface ParseOptions {
  /** The text is complete (finished message): every block is final, every code block closed. */
  final?: boolean;
}
