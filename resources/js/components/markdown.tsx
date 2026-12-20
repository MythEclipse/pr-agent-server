// A small, dependency-free Markdown renderer for review bodies.
//
// WHY NOT `dangerouslySetInnerHTML`. Review text comes from a model, is stored
// verbatim and is shown to an admin; handing it to a Markdown-to-HTML library
// and injecting the result is an XSS surface for no benefit. This renders to
// React elements instead, so text is always text, and links are limited to
// http(s).
//
// Scope is what the review templates actually emit: headings, paragraphs,
// bullet/numbered lists (nested), fenced code, tables, blockquotes, rules,
// inline code, bold, italic, strike and links.

import { Fragment, type ReactNode } from 'react';
import { cn } from '@/libs/clsx';

const INLINE = /(`[^`]+`|\*\*[^*]+\*\*|__[^_]+__|\*[^*\s][^*]*\*|_[^_\s][^_]*_|~~[^~]+~~|\[[^\]]+\]\([^)]+\))/g;

function inline(text: string, keyPrefix: string): ReactNode[] {
    const out: ReactNode[] = [];
    let last = 0;
    let n = 0;
    for (const match of text.matchAll(INLINE)) {
        const index = match.index ?? 0;
        if (index > last) out.push(text.slice(last, index));
        const token = match[0];
        const key = `${keyPrefix}-${n++}`;
        if (token.startsWith('`')) {
            out.push(
                <code key={key} className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[0.85em] text-slate-800">
                    {token.slice(1, -1)}
                </code>,
            );
        } else if (token.startsWith('**') || token.startsWith('__')) {
            out.push(<strong key={key}>{inline(token.slice(2, -2), key)}</strong>);
        } else if (token.startsWith('~~')) {
            out.push(<del key={key}>{inline(token.slice(2, -2), key)}</del>);
        } else if (token.startsWith('[')) {
            const m = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(token);
            const href = m?.[2] ?? '';
            if (m && /^https?:\/\//i.test(href)) {
                out.push(
                    <a
                        key={key}
                        href={href}
                        target="_blank"
                        rel="noreferrer noopener"
                        className="font-medium text-sky-700 underline decoration-sky-300 underline-offset-2 hover:decoration-sky-700"
                    >
                        {m[1]}
                    </a>,
                );
            } else {
                out.push(token);
            }
        } else {
            out.push(<em key={key}>{inline(token.slice(1, -1), key)}</em>);
        }
        last = index + token.length;
    }
    if (last < text.length) out.push(text.slice(last));
    return out;
}

interface ListItem {
    text: string;
    ordered: boolean;
    depth: number;
    children: ListItem[];
}

const LIST_ITEM = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/;
const HEADING = /^(#{1,6})\s+(.*)$/;
const TABLE_SEPARATOR = /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)+\|?\s*$/;
const RULE = /^(?:-{3,}|\*{3,}|_{3,})\s*$/;

function keyedCells(values: string[], prefix: string): { key: string; value: string }[] {
    return values.map((value, i) => ({ key: `${prefix}-${i}-${value}`, value }));
}

function splitRow(line: string): string[] {
    let body = line.trim();
    if (body.startsWith('|')) body = body.slice(1);
    if (body.endsWith('|')) body = body.slice(0, -1);
    return body.split('|').map((cell) => cell.trim());
}

function startsBlock(lines: string[], i: number): boolean {
    const line = (lines[i] ?? '').trim();
    if (line === '') return true;
    if (line.startsWith('```')) return true;
    if (HEADING.test(line)) return true;
    if (RULE.test(line)) return true;
    if (line.startsWith('>')) return true;
    if (LIST_ITEM.test(lines[i] ?? '')) return true;
    if (line.startsWith('|') && TABLE_SEPARATOR.test(lines[i + 1] ?? '')) return true;
    return false;
}

function renderList(items: ListItem[], keyPrefix: string): ReactNode {
    let n = 0;
    const nextKey = (part: string): string => `${keyPrefix}-${part}-${n++}`;
    const runs: {
        key: string;
        ordered: boolean;
        items: { key: string; item: ListItem }[];
    }[] = [];
    for (const item of items) {
        const entry = { key: nextKey('item'), item };
        const current = runs[runs.length - 1];
        if (current && current.ordered === item.ordered) current.items.push(entry);
        else runs.push({ key: nextKey('run'), ordered: item.ordered, items: [entry] });
    }
    return runs.map((run) => {
        const Tag = run.ordered ? 'ol' : 'ul';
        return (
            <Tag
                key={run.key}
                className={cn('space-y-1 pl-5 marker:text-slate-400', run.ordered ? 'list-decimal' : 'list-disc')}
            >
                {run.items.map(({ key: itemKey, item }) => (
                    <li key={itemKey} className="pl-0.5">
                        {inline(item.text, itemKey)}
                        {item.children.length > 0 ? (
                            <div className="mt-1">{renderList(item.children, `${itemKey}-c`)}</div>
                        ) : null}
                    </li>
                ))}
            </Tag>
        );
    });
}

function buildListTree(items: ListItem[]): ListItem[] {
    const roots: ListItem[] = [];
    const stack: ListItem[] = [];
    for (const item of items) {
        while (stack.length > 0 && (stack[stack.length - 1] as ListItem).depth >= item.depth) {
            stack.pop();
        }
        const parent = stack[stack.length - 1];
        if (parent) parent.children.push(item);
        else roots.push(item);
        stack.push(item);
    }
    return roots;
}

export function Markdown({ source, className }: { source: string; className?: string }) {
    const lines = source.replace(/\r\n?/g, '\n').split('\n');
    const blocks: ReactNode[] = [];
    let i = 0;
    let key = 0;
    const push = (node: ReactNode) => {
        blocks.push(<Fragment key={`block-${key++}`}>{node}</Fragment>);
    };

    while (i < lines.length) {
        const line = lines[i] ?? '';
        const trimmed = line.trim();
        if (trimmed === '') {
            i++;
            continue;
        }

        // Fenced code.
        const fence = /^```(\S*)/.exec(trimmed);
        if (fence) {
            const language = fence[1] ?? '';
            const body: string[] = [];
            i++;
            while (i < lines.length && !(lines[i] ?? '').trim().startsWith('```')) {
                body.push(lines[i] ?? '');
                i++;
            }
            if (i < lines.length) i++; // closing fence
            push(
                <div className="overflow-hidden rounded-lg border border-slate-200 bg-slate-50">
                    {language ? (
                        <div className="border-b border-slate-200 bg-white px-3 py-1.5 font-mono text-[11px] tracking-wide text-slate-400 uppercase">
                            {language}
                        </div>
                    ) : null}
                    <pre className="overflow-x-auto px-4 py-3 font-mono text-xs leading-relaxed text-slate-800">
                        <code>{body.join('\n')}</code>
                    </pre>
                </div>,
            );
            continue;
        }

        // Table.
        if (trimmed.startsWith('|') && TABLE_SEPARATOR.test(lines[i + 1] ?? '')) {
            const header = splitRow(trimmed);
            i += 2;
            const rows: string[][] = [];
            while (i < lines.length && (lines[i] ?? '').trim().startsWith('|')) {
                rows.push(splitRow(lines[i] ?? ''));
                i++;
            }
            const headerCells = keyedCells(header, 'h');
            const bodyRows = rows.map((row, rowIndex) => ({
                key: `r-${rowIndex}-${row.join('|')}`,
                cells: keyedCells(
                    header.map((_, cellIndex) => row[cellIndex] ?? ''),
                    `c-${rowIndex}`,
                ),
            }));
            push(
                <div className="overflow-x-auto rounded-lg border border-slate-200">
                    <table className="w-full text-left text-sm">
                        <thead className="bg-slate-50 text-xs tracking-wide text-slate-500 uppercase">
                            <tr>
                                {headerCells.map(({ key: cellKey, value }) => (
                                    <th key={cellKey} className="px-3 py-2 font-medium">
                                        {inline(value, cellKey)}
                                    </th>
                                ))}
                            </tr>
                        </thead>
                        <tbody>
                            {bodyRows.map((row) => (
                                <tr key={row.key} className="border-t border-slate-200">
                                    {row.cells.map(({ key: cellKey, value }) => (
                                        <td key={cellKey} className="px-3 py-2 align-top text-slate-700">
                                            {inline(value, cellKey)}
                                        </td>
                                    ))}
                                </tr>
                            ))}
                        </tbody>
                    </table>
                </div>,
            );
            continue;
        }

        // Heading.
        const heading = HEADING.exec(trimmed);
        if (heading) {
            const level = (heading[1] ?? '#').length;
            const text = inline(heading[2] ?? '', `hd-${key}`);
            const classes =
                level <= 1
                    ? 'text-lg font-semibold text-slate-900'
                    : level === 2
                      ? 'text-base font-semibold text-slate-900'
                      : 'text-sm font-semibold text-slate-900';
            push(<div className={cn('pt-1 first:pt-0', classes)}>{text}</div>);
            i++;
            continue;
        }

        // Horizontal rule.
        if (RULE.test(trimmed)) {
            push(<hr className="border-slate-200" />);
            i++;
            continue;
        }

        // Blockquote.
        if (trimmed.startsWith('>')) {
            const body: string[] = [];
            while (i < lines.length && (lines[i] ?? '').trim().startsWith('>')) {
                body.push((lines[i] ?? '').trim().replace(/^>\s?/, ''));
                i++;
            }
            push(
                <blockquote className="border-l-2 border-slate-300 pl-4 text-slate-600 italic">
                    {inline(body.join(' '), `bq-${key}`)}
                </blockquote>,
            );
            continue;
        }

        // List (possibly nested, possibly with blank lines between items).
        if (LIST_ITEM.test(line)) {
            const items: ListItem[] = [];
            while (i < lines.length) {
                const current = lines[i] ?? '';
                const m = LIST_ITEM.exec(current);
                if (m) {
                    const indent = (m[1] ?? '').replace(/\t/g, '  ').length;
                    items.push({
                        text: m[3] ?? '',
                        ordered: /\d/.test(m[2] ?? ''),
                        depth: Math.floor(indent / 2),
                        children: [],
                    });
                    i++;
                    continue;
                }
                if (current.trim() === '') {
                    // A blank line ends the list unless the next non-blank line is
                    // another item at the same or deeper level.
                    let j = i + 1;
                    while (j < lines.length && (lines[j] ?? '').trim() === '') j++;
                    if (j < lines.length && LIST_ITEM.test(lines[j] ?? '')) {
                        i = j;
                        continue;
                    }
                    break;
                }
                // Indented continuation of the previous item.
                if (/^\s+/.test(current) && items.length > 0) {
                    const lastItem = items[items.length - 1] as ListItem;
                    lastItem.text = `${lastItem.text} ${current.trim()}`;
                    i++;
                    continue;
                }
                break;
            }
            push(renderList(buildListTree(items), `list-${key}`));
            continue;
        }

        // Paragraph: consecutive plain lines, preserving the author's line breaks.
        const paragraph: string[] = [];
        while (i < lines.length && !startsBlock(lines, i)) {
            paragraph.push((lines[i] ?? '').trim());
            i++;
        }
        push(
            <p className="leading-relaxed whitespace-pre-line text-slate-700">
                {inline(paragraph.join('\n'), `p-${key}`)}
            </p>,
        );
    }

    return <div className={cn('space-y-4 text-sm', className)}>{blocks}</div>;
}
