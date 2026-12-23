/*!
 * HTML エディターのデザイン編集とプレビュー。
 * Copyright (c) 2026 EnterSystem CO.,LTD.
 * SPDX-License-Identifier: Apache-2.0
 */
(() => {
	"use strict";

	const site = "https://site.hayate.invalid";
	const blocks = "p,h1,h2,h3,h4,h5,h6";
	const policy = [
		"default-src 'none'", "script-src 'none'", "frame-src 'none'", "form-action 'none'",
		"base-uri " + site, "style-src 'unsafe-inline' " + site,
		"img-src data: " + site, "font-src data: " + site, "media-src " + site
	].join("; ");

	/**
	 * jQuery の高さ判定と対になったクラス切替だけを読み取る。
	 * セレクターは単一の要素名・クラス・ID に限り、サイトのコードは評価しない。
	 */
	function headerRule(text) {
		const code = text.replace(/\/\*[\s\S]*?\*\/|\/\/[^\r\n]*/g, "").replace(/\s+/g, "");
		const height = /(?:var|let|const)([\w$]+)=\$\(['"]([.#]?[\w-]+)['"]\)\.outerHeight\(\);/g;
		for (const match of code.matchAll(height)) {
			const block = code.slice(match.index + match[0].length, match.index + match[0].length + 600);
			const target = /^(?:var|let|const)([\w$]+)=\$\(['"]header['"]\);/.exec(block);
			if (!target || !block.includes("$(window).on(")) continue;
			const test = "if($(window).scrollTop()<" + match[1] + "){";
			const start = block.indexOf(test);
			if (start < 0) continue;
			const pair = /^([\w$]+)\.removeClass\(['"]([\w-]+)['"]\);?}else\{\1\.addClass\(['"]\2['"]\);?}/.exec(block.slice(start + test.length));
			if (pair && pair[1] === target[1]) return {selector: match[2], name: pair[2]};
		}
	}

	/** 固定ヘッダーがあるページのローカル参照だけを調べ、古い表示には反映しない。 */
	async function restoreHeader(page, current) {
		const header = page.querySelector("body > header");
		const view = page.defaultView;
		if (!header || view.getComputedStyle(header).position !== "fixed") return;
		for (const script of Array.from(page.scripts).reverse().slice(0, 24)) {
			if (!current()) return;
			try {
				let text = script.textContent;
				if (script.hasAttribute("src")) {
					const url = new URL(script.src);
					if (url.origin !== site || !/\.js$/i.test(url.pathname)) continue;
					url.search = "?layout-source";
					url.hash = "";
					const response = await fetch(url, {credentials: "omit", redirect: "error"});
					if (!response.ok || !current()) continue;
					text = await response.text();
				}
				if (!current()) return;
				if (text.length > 524288 || !text.includes("outerHeight")) continue;
				const rule = headerRule(text);
				if (!rule) continue;
				const hero = page.querySelector(rule.selector);
				const update = () => {
					if (!current()) return;
					const enabled = !hero || view.scrollY >= hero.offsetHeight;
					if (header.classList.contains(rule.name) === enabled) return;
					displayHeaders.add(header);
					header.classList.toggle(rule.name, enabled);
				};
				update();
				if (hero) {
					view.addEventListener("scroll", update, {passive: true});
					view.addEventListener("resize", update);
				}
				return;
			} catch { /* 参照切れや未対応の記述では静的な表示を保つ。 */ }
		}
	}
	// 表示専用のクラス変化を本文の編集履歴や保存内容に混ぜない。
	const displayHeaders = new WeakSet();

	/** HTML の文字データ、二重引用符で囲む属性値をそれぞれエスケープする。 */
	const escapeText = text => text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
	const escapeAttribute = text => escapeText(text).replaceAll('"', "&quot;");

	/**
	 * 開始タグと原文の位置を対応付ける。DOM の構築と文字参照の解釈はブラウザーに任せる。
	 * 引用符内の >、コメント、スクリプトやスタイル内のタグ風の文字は読み飛ばす。
	 */
	function prepare(source, marker) {
		const tokens = [];
		const view = [];
		const templates = [];
		const tags = /<!--[^]*?-->|<![^>]*>|<\?[^>]*>|<(\/?)([a-zA-Z][^\s/>]*)(?=[\s/>])(?:"[^"]*"|'[^']*'|[^'">])*>/g;
		let offset = 0;
		function append(kind, end, name = "", display) {
			const raw = source.slice(offset, end);
			tokens.push({kind, name, raw, start: offset});
			view.push(display ?? raw);
			offset = end;
		}
		for (let match; (match = tags.exec(source));) {
			if (match.index > offset) append("text", match.index);
			const [raw, closing, tag] = match;
			const name = tag?.toLowerCase();
			if (!name || closing) {
				append(closing ? "close" : "comment", tags.lastIndex, name);
				if (name === "template" && templates.length) templates.pop().afterTemplate = tokens.length;
				continue;
			}
			// 既存の基準 URL、再読み込み、先読み等は表示中だけ無効にする。
			if (name === "base" || name === "meta" ||
				(name === "link" && !/\srel\s*=\s*(?:"stylesheet"|'stylesheet'|stylesheet(?=[\s/>]))/i.test(raw))) {
				append("comment", tags.lastIndex, "", "<!-- -->");
				continue;
			}
			const marked = "<" + tag + " " + marker + "=" + tokens.length + " " + raw.slice(1 + tag.length);
			append("open", tags.lastIndex, name, marked);
			if (name === "template") templates.push(tokens.at(-1));
			if (/^(script|style|textarea|title|xmp|iframe|noembed|noframes|plaintext)$/.test(name)) {
				const end = new RegExp("<\\/" + name + "(?=[\\s/>])", "ig");
				end.lastIndex = offset;
				const next = name === "plaintext" ? source.length : end.exec(source)?.index ?? source.length;
				if (next > offset) append("text", next);
				tags.lastIndex = next;
			}
		}
		if (offset < source.length) append("text", source.length);
		return {tokens, html: view.join("")};
	}

	/** 変更する属性以外の空白、引用方法、属性の順序は元の開始タグのままにする。 */
	function updateAttribute(open, name, value) {
		const attrs = /\s+([^\s=/>]+)(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]*))?/g;
		const replacement = value === null ? "" : name + '="' + escapeAttribute(value) + '"';
		for (let match; (match = attrs.exec(open));) {
			if (match[1].toLowerCase() !== name) continue;
			const whitespace = replacement ? match[0].match(/^\s+/)[0] : "";
			return open.slice(0, match.index) + whitespace + replacement + open.slice(attrs.lastIndex);
		}
		return replacement ? open.replace(/\/?\s*>$/, end => " " + replacement + end) : open;
	}

	/** 文字参照と CRLF を含む原文で、表示上の文字位置に対応する境界を求める。 */
	function textOffset(raw, offset) {
		const entities = /&(?:#[xX][0-9a-fA-F]+|#\d+|[a-zA-Z][a-zA-Z0-9]*);?|\r\n/g;
		let decoder;
		for (let match; (match = entities.exec(raw)) && match.index < offset;) {
			// マッチするのは文字参照候補と改行だけで、タグや属性は含まれない。
			decoder ??= document.createElement("textarea");
			decoder.innerHTML = match[0];
			offset += match[0].length - decoder.value.length;
		}
		return Math.min(raw.length, offset);
	}

	/** 変更された文字だけをエスケープし、前後の実体参照の表記や改行は原文を使う。 */
	function editText(raw, previous, text) {
		if (!previous) return escapeText(text);
		if (previous === text) return raw;
		let start = 0;
		let end = 0;
		const limit = Math.min(previous.length, text.length);
		while (start < limit && previous[start] === text[start]) start++;
		if (start && /[\uD800-\uDBFF]/.test(previous[start - 1])) start--;
		while (end < limit - start && previous.at(-1 - end) === text.at(-1 - end)) end++;
		if (end && /[\uDC00-\uDFFF]/.test(previous.at(-end))) end--;
		return raw.slice(0, textOffset(raw, start)) + escapeText(text.slice(start, text.length - end)) +
			raw.slice(textOffset(raw, previous.length - end));
	}

	/**
	 * 本文と原文を一度だけ対応付ける。ブラウザーが補う tbody 等にはタグを割り当てない。
	 * 省略された終了タグや、本文外の宣言、コメント、ヘッダー等も元のまま保持する。
	 */
	function indexDocument(doc, source, tokens, marker) {
		const parts = new WeakMap();
		const number = node => node?.hasAttribute(marker) ? Number(node.getAttribute(marker)) : -1;
		const body = doc.body;
		let index = number(body) + 1;
		const implicitBody = !index;
		if (implicitBody) {
			// body のない断片では、head に属する要素を除いた最初の本文から編集する。
			for (const node of doc.head.querySelectorAll("[" + marker + "]")) {
				const id = number(node);
				index = tokens[id].afterTemplate ?? id + 1;
				if (node.firstChild && tokens[index]?.kind === "text") index++;
				if (tokens[index]?.kind === "close" && tokens[index].name === node.localName) index++;
			}
			while (index < tokens.length && (tokens[index].kind === "comment" ||
				/^(head|html)$/.test(tokens[index].name) && tokens[index].kind === "open" ||
				tokens[index].kind === "close" && tokens[index].name === "head" ||
				tokens[index].kind === "text" && !tokens[index].raw.trim())) index++;
		}
		const position = () => tokens[index]?.start ?? source.length;
		const prefix = source.slice(0, position());
		function read(node) {
			const start = position();
			const part = {lead: "", open: "", close: ""};
			parts.set(node, part);
			if (node.nodeType === 1) {
				const id = number(node);
				if (id >= index) {
					index = id;
					part.lead = source.slice(start, position());
					part.open = tokens[index++].raw;
				}
				node.removeAttribute(marker);
				for (const child of node.childNodes) read(child);
				// template の子は通常の子ノード列にはないので、内部を一つの原文として残す。
				if (tokens[id]?.afterTemplate) {
					const from = position();
					index = tokens[id].afterTemplate;
					part.close = source.slice(from, position());
				} else if (part.open && tokens[index]?.kind === "close" && tokens[index].name === node.localName) {
					part.close = tokens[index++].raw;
				}
			} else if (tokens[index]?.kind === (node.nodeType === 3 ? "text" : "comment")) {
				if (node.nodeType === 3) {
					// HTML パーサーが本文冒頭や pre の直後に読み飛ばした空白も原文に残す。
					if (!node.previousSibling) {
						const raw = tokens[index].raw;
						if (implicitBody && node.parentNode === body) part.lead = raw.match(/^[\t\n\f\r ]*/)[0];
						else if (node.parentElement.matches("pre,textarea,listing")) part.lead = raw.match(/^\r?\n|^\r/)?.[0] ?? "";
					}
					part.text = node.data;
				}
				index++;
			}
			part.html = source.slice(start, position());
		}
		const root = {lead: "", open: "", close: ""};
		parts.set(body, root);
		body.removeAttribute(marker);
		for (const child of body.childNodes) read(child);
		root.html = source.slice(prefix.length, position());
		const suffix = source.slice(position());

		/** 変更のあった枝だけを作り直す。新規の要素も子孫を含めて再出力しない。 */
		function commit(records) {
			const dirty = new Set();
			for (const record of records) {
				const node = record.target;
				if (!body.contains(node)) continue;
				if (record.type === "attributes") {
					const name = record.attributeName;
					if (name === marker || node === body || (name === "class" && displayHeaders.has(node))) continue;
					const part = parts.get(node);
					if (part) part.open = updateAttribute(part.open, name, node.getAttribute(name));
				}
				for (let parent = node; parent && !dirty.has(parent); parent = parent.parentNode) {
					dirty.add(parent);
					if (parent === body) break;
				}
			}
			function write(node) {
				let part = parts.get(node);
				if (part?.html != null && !dirty.has(node)) return part.html;
				if (!part) {
					part = {lead: "", open: "", close: ""};
					if (node.nodeType === 1) {
						const copy = node.cloneNode(false);
						copy.removeAttribute(marker);
						const empty = copy.outerHTML;
						part.close = empty.match(/<\/[^>]+>$/)?.[0] ?? "";
						part.open = empty.slice(0, empty.length - part.close.length);
					}
					parts.set(node, part);
				}
				if (node.nodeType === 1) {
					part.html = part.lead + part.open + Array.from(node.childNodes, write).join("") + part.close;
				} else if (node.nodeType === 3) {
					part.html = part.lead + editText(part.html?.slice(part.lead.length), part.text, node.data);
					part.text = node.data;
				} else {
					part.html = "<!--" + node.data + "-->";
				}
				return part.html;
			}
			return prefix + write(body) + suffix;
		}

		/** UTF-16 単位で現在の開始位置を求める。変更していない兄弟は記録した長さを使う。 */
		function start(node) {
			let offset = prefix.length;
			while (node && node !== body) {
				offset += parts.get(node)?.lead.length ?? 0;
				for (let prev = node.previousSibling; prev; prev = prev.previousSibling) {
					offset += parts.get(prev)?.html.length ?? 0;
				}
				node = node.parentNode;
				offset += parts.get(node)?.open.length ?? 0;
			}
			return offset;
		}

		/** 原文の位置を含む最も内側の要素を返す。 */
		function find(offset) {
			let node = body;
			let cursor = prefix.length;
			while (node) {
				const part = parts.get(node);
				cursor += part.lead.length + part.open.length;
				if (offset < cursor) return node;
				let child = node.firstChild;
				while (child && cursor + parts.get(child).html.length <= offset) {
					cursor += parts.get(child).html.length;
					child = child.nextSibling;
				}
				if (child?.nodeType !== 1) return node;
				node = child;
			}
			return body;
		}
		return {commit, start, find, parts};
	}

	/** 選択範囲の端点を原文の UTF-16 オフセットに戻す。改行と文字参照の長さを補正する。 */
	function boundary(index, node, offset) {
		const part = index.parts.get(node);
		let position = index.start(node) + part.open.length;
		if (node.nodeType === 1) {
			for (let i = 0; i < offset; i++) position += index.parts.get(node.childNodes[i]).html.length;
			return position;
		}
		const raw = part.html.slice(part.lead.length);
		return position + (raw === node.data ? offset : textOffset(raw, offset));
	}

	/** 文字ノードを表示上の位置で分け、前後の文字参照や改行の原文を対応付けて後半を返す。 */
	function splitSourceText(parts, node, offset) {
		const part = parts.get(node);
		const rest = node.splitText(offset);
		if (part?.text) {
			const cut = part.lead.length + textOffset(part.html.slice(part.lead.length), offset);
			parts.set(rest, {lead: "", open: "", close: "", text: rest.data, html: part.html.slice(cut)});
			part.html = part.html.slice(0, cut);
			part.text = node.data;
		}
		return rest;
	}

	/**
	 * ブラウザーが書式変更や挿入時に隣の文字ノードを作り直す前に、原文を保ったまま端点で分ける。
	 * 同じノード内の範囲でも先頭の位置がずれないよう末尾から処理する。
	 */
	function splitSelection(parts, range) {
		const {startContainer, startOffset, endContainer, endOffset} = range;
		if (range.collapsed) {
			if (startContainer.nodeType !== 3) return;
			if (startOffset === 0) range.setStartBefore(startContainer);
			else if (startOffset === startContainer.length) range.setStartAfter(startContainer);
			else range.setStartBefore(splitSourceText(parts, startContainer, startOffset));
			range.collapse(true);
			return;
		}
		if (endContainer.nodeType === 3 && endOffset > 0 && endOffset < endContainer.length) {
			splitSourceText(parts, endContainer, endOffset);
		}
		if (startContainer.nodeType === 3 && startOffset > 0 && startOffset < startContainer.length) {
			range.setStart(splitSourceText(parts, startContainer, startOffset), 0);
		}
	}

	/** 選択範囲内の文字列ごとに span を作り、異なる段落や既存の書式を保持する。 */
	function styleText(index, range, property, value) {
		const root = range.commonAncestorContainer;
		const doc = root.ownerDocument;
		const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT);
		const segments = [];
		for (let node = root; node; node = walker.nextNode()) {
			if (node.nodeType !== 3 || !range.intersectsNode(node) || node.parentElement.closest("script,style")) continue;
			const from = node === range.startContainer ? range.startOffset : 0;
			const to = node === range.endContainer ? range.endOffset : node.length;
			if (from < to) segments.push({node, from, to});
		}
		const spans = [];
		for (const {node, from, to} of segments) {
			if (to < node.length) splitSourceText(index.parts, node, to);
			const text = from ? splitSourceText(index.parts, node, from) : node;
			const span = doc.createElement("span");
			span.style[property] = value;
			text.replaceWith(span);
			span.append(text);
			spans.push(span);
		}
		if (spans.length) {
			range.setStart(spans[0].firstChild, 0);
			range.setEnd(spans.at(-1).lastChild, spans.at(-1).lastChild.length);
		}
	}

	/** 空のセルもクリックして入力できるよう改行を置く。 */
	function emptyCell(doc, tag = "td") {
		const cell = doc.createElement(tag);
		cell.append(doc.createElement("br"));
		return cell;
	}

	/** 表は段落の外に挿入する。選択中の段落とその前後の要素は残す。 */
	function insertTable(doc, range, rows, cols) {
		const table = doc.createElement("table");
		table.setAttribute("border", "1");
		const section = table.createTBody();
		for (let i = 0; i < rows; i++) {
			const row = section.insertRow();
			for (let j = 0; j < cols; j++) row.append(emptyCell(doc));
		}
		const start = range.startContainer;
		const block = (start.nodeType === 1 ? start : start.parentElement).closest(blocks + ",pre");
		if (block) range.setStartAfter(block);
		range.collapse(true);
		range.insertNode(table);
		return table.rows[0].cells[0];
	}

	/** 選択したセルの下または右に追加する。削除後は最寄りのセルへ移る。 */
	function editTable(cell, action) {
		const table = cell.closest("table");
		const row = cell.parentElement;
		const col = cell.cellIndex;
		const rows = Array.from(table.rows);
		const doc = cell.ownerDocument;
		if (rows.some(r => r.cells.length !== row.cells.length ||
			Array.from(r.cells).some(c => c.colSpan !== 1 || c.rowSpan !== 1))) return null;
		switch (action) {
		case "addRow": {
			const next = doc.createElement("tr");
			for (const current of row.cells) next.append(emptyCell(doc, current.localName));
			row.after(next);
			return next.cells[col];
		}
		case "deleteRow": {
			if (rows.length < 2) return null;
			const adjacent = rows[row.rowIndex + 1] || rows[row.rowIndex - 1];
			row.remove();
			return adjacent.cells[col];
		}
		case "addColumn":
			for (const current of rows) current.cells[col].after(emptyCell(doc, current.cells[col].localName));
			return row.cells[col + 1];
		case "deleteColumn":
			if (row.cells.length < 2) return null;
			for (const current of rows) current.cells[col].remove();
			return row.cells[col] || row.cells[col - 1];
		}
	}

	/**
	 * 表示先のフレームとシェルの通知先を受け取る。
	 * 編集対象の HTML はスクリプト実行権限のない子文書だけに読み込む。
	 */
	window.createDesign = (frame, events) => {
		const host = frame.ownerDocument;
		const marker = "data-hayate-" + crypto.getRandomValues(new Uint32Array(1))[0];
		let source, base, preview, doc, index, observer;
		let selected, savedRange, pendingOffset, generation = 0;
		const fail = name => events.error(events.t(name));
		frame.setAttribute("sandbox", "allow-same-origin");
		frame.referrerPolicy = "no-referrer";

		/** 選択枠と編集補助のスタイルだけを切り替え、ページの配色や保存内容を保つ。 */
		function theme() {
			if (!doc || preview) return;
			const root = host.documentElement;
			const accent = getComputedStyle(root).getPropertyValue("--accent").trim() ||
				(root.classList.contains("dark") ? "#85c8ff" : "#0068ba");
			const style = doc.head.querySelector("style[" + marker + "]") || doc.createElement("style");
			style.setAttribute(marker, "");
			style.textContent = "@media screen {body{min-height:85vh;outline:none} td,th{min-width:1em}" +
				"[" + marker + "]{outline:2px solid " + accent + "!important;outline-offset:1px}}";
			if (!style.isConnected) doc.head.append(style);
		}
		new MutationObserver(theme).observe(host.documentElement, {attributes: true, attributeFilter: ["class", "style"]});

		/** 選択全体を含むリンク、または要素自体を選択したリンクを返す。 */
		function selectedLink() {
			const anchor = selected?.closest("a");
			if (anchor && savedRange && (anchor.contains(savedRange.commonAncestorContainer) ||
				(savedRange.startContainer === anchor.parentNode && savedRange.endContainer === anchor.parentNode &&
					savedRange.endOffset === savedRange.startOffset + 1))) return anchor;
		}

		/** アイコンや非表示の補足、スクリプトを除き、リンクの表示文字列を構成するノードを順に返す。 */
		function linkTexts(link) {
			const walker = link.ownerDocument.createTreeWalker(link, NodeFilter.SHOW_TEXT);
			const nodes = [];
			for (let node; (node = walker.nextNode());) {
				if (node.parentElement.closest("script,style,svg,[hidden],[aria-hidden=true]")) continue;
				if (nodes.length || node.data.trim()) nodes.push(node);
			}
			while (nodes.length && !nodes.at(-1).data.trim()) nodes.pop();
			return nodes;
		}

		/** シェルの入力欄用に現在の段落、画像とリンクの値を返す。パスは相対表記のまま渡す。 */
		function selection() {
			const image = selected?.closest("img");
			const link = selectedLink();
			const range = savedRange || null;
			const dimension = name => {
				const pixels = image?.style[name].match(/^(\d+)px$/);
				return Number(pixels?.[1] ?? image?.getAttribute(name)) || 0;
			};
			return {
				block: selected?.closest(blocks)?.localName || "",
				src: image?.getAttribute("src") || "",
				alt: (image?.getAttribute("alt") || "").replace(/[\r\n]/g, ""),
				width: dimension("width"),
				height: dimension("height"),
				href: link?.getAttribute("href") || "",
				// 入力ごとの段落表示では長い選択範囲を走査せず、ダイアログで必要なときだけ求める。
				get linkText() {
					const text = link ? linkTexts(link).map(node => node.data).join("") : range?.toString() || "";
					return text.replace(/[\r\n]/g, "");
				},
				blank: link?.getAttribute("target")?.toLowerCase() === "_blank"
			};
		}

		function highlight(node) {
			if (node === selected) return;
			selected?.removeAttribute(marker);
			selected = node;
			if (!preview && node && node !== doc.body) node.setAttribute(marker, "");
		}

		/** 編集側からの通知でシェルのソース欄と履歴を更新する。 */
		function synchronize(records) {
			if (!records.length || !doc) return;
			const next = index.commit(records);
			if (next === source) return;
			source = next;
			events.change(source);
		}

		/** フォーカスがツールバーへ移っても操作開始時の選択を再利用できるよう保持する。 */
		function capture() {
			if (preview || !doc) return;
			const current = doc.getSelection();
			if (!current?.rangeCount) return;
			const range = current.getRangeAt(0);
			if (!doc.body.contains(range.commonAncestorContainer)) return;
			synchronize(observer.takeRecords());
			savedRange = range.cloneRange();
			let node = range.startContainer;
			if (node.nodeType !== 1) node = node.parentElement;
			const child = range.startContainer.childNodes[range.startOffset];
			if (range.startContainer === range.endContainer && range.endOffset === range.startOffset + 1 &&
				child?.nodeType === 1) node = child;
			highlight(node);
			const path = [];
			for (let current = node; current; current = current.parentElement) {
				path.unshift(current.localName + (current.id ? "#" + current.id : ""));
				if (current === doc.body) break;
			}
			events.select(boundary(index, range.startContainer, range.startOffset),
				boundary(index, range.endContainer, range.endOffset), path.join(" › "));
		}

		function restore(range) {
			doc.body.focus({preventScroll: true});
			const current = doc.getSelection();
			current.removeAllRanges();
			current.addRange(range);
		}

		/** 原文の文字境界を本文に対応付ける。タグや文字参照の途中は編集先にしない。 */
		function textPoint(offset, end) {
			const parent = index.find(end ? offset - 1 : offset);
			if (parent.closest("script,style,textarea")) return;
			let position = index.start(parent) + index.parts.get(parent).open.length;
			for (const node of parent.childNodes) {
				const part = index.parts.get(node);
				const next = position + part.html.length;
				if (node.nodeType === 3 && offset >= position + part.lead.length && offset <= next) {
					let lo = 0, hi = node.length;
					while (lo <= hi) {
						const mid = (lo + hi) >>> 1;
						const current = boundary(index, node, mid);
						if (current === offset) return [node, mid];
						if (current < offset) lo = mid + 1;
						else hi = mid - 1;
					}
				}
				position = next;
			}
		}

		/** 原文側の選択を反映する。読み込み待ちでは最後の要求だけを保持する。 */
		function reveal(offset, end = offset) {
			if (!doc) {
				pendingOffset = [offset, end];
				return;
			}
			const element = index.find(offset);
			highlight(element);
			element.scrollIntoView({block: "nearest", inline: "nearest"});
			savedRange = doc.createRange();
			if (end > offset) {
				const from = textPoint(offset, false), to = textPoint(end, true);
				if (!from || !to) {
					savedRange = false;
					return;
				}
				savedRange.setStart(...from);
				savedRange.setEnd(...to);
				if (savedRange.collapsed) savedRange = false;
			} else if (element.localName === "img") savedRange.selectNode(element);
			else {
				savedRange.selectNodeContents(element);
				savedRange.collapse(true);
			}
		}

		/**
		 * 段落・見出しのタグ名だけを変更する。属性の表記と子要素、選択の端点を引き継ぐ。
		 * 対象外の要素と未対応のタグでは本文を変更しない。
		 */
		function setBlock(range, tag) {
			const block = selected?.closest(blocks);
			if (!block || !/^(p|h[1-6])$/.test(tag)) {
				fail("selectBlock");
				return;
			}
			if (tag === block.localName) return;
			const next = doc.createElement(tag);
			for (const attr of block.attributes) {
				if (attr.name !== marker) next.setAttributeNode(attr.cloneNode());
			}
			// p の終了タグは原文で省略されていても、見出しへの変更後は必ず閉じる。
			const part = index.parts.get(block);
			index.parts.set(next, {
				lead: part.lead,
				open: part.open.replace(/^<[^\s/>]+/, "<" + tag) || "<" + tag + ">",
				close: part.close.replace(/^<\/[^\s/>]+/, "</" + tag) || "</" + tag + ">"
			});
			const {startContainer, startOffset, endContainer, endOffset} = range;
			while (block.firstChild) next.append(block.firstChild);
			block.replaceWith(next);
			range.setStart(startContainer === block ? next : startContainer, startOffset);
			range.setEnd(endContainer === block ? next : endContainer, endOffset);
			restore(range);
		}

		/** 既存の画像は指定された項目だけを書き換える。寸法の 0 は未指定。新規挿入にパスがなければ失敗する。 */
		function setImage(range, value) {
			const image = selected?.closest("img") || doc.createElement("img");
			const src = value.src?.trim();
			if (!src && !image.isConnected) {
				fail("imagePathError");
				return false;
			}
			if (src && src !== image.getAttribute("src")?.trim()) {
				// 画面幅や対応形式ごとの候補は個別の編集が必要なので、他の属性を変える前に止める。
				if (image.matches("picture > source[srcset] ~ img")) {
					fail("pictureError");
					return false;
				}
				// src より優先される旧画像の候補は差し替え時だけ解除する。
				image.removeAttribute("srcset");
				image.setAttribute("src", src);
			}
			const previous = selection();
			if (typeof value.alt === "string" && value.alt !== previous.alt) image.setAttribute("alt", value.alt);
			for (const attr of ["width", "height"]) {
				const size = Number(value[attr]);
				if (Number.isInteger(size) && size > 0 && size !== previous[attr]) {
					if (image.style[attr]) image.style.setProperty(attr, size + "px", image.style.getPropertyPriority(attr));
					else image.setAttribute(attr, size);
				}
			}
			if (!image.isConnected) {
				if (!image.hasAttribute("alt")) image.alt = "";
				splitSelection(index.parts, range);
				range.deleteContents();
				range.insertNode(image);
			}
			range.selectNode(image);
			return true;
		}

		/** 選択範囲に重なるリンクだけを返し、移動先の名前のみを定義したアンカーは除く。 */
		function linksIn(range) {
			const root = range.commonAncestorContainer;
			const element = root.nodeType === 1 ? root : root.parentElement;
			const link = element.closest("a[href]");
			if (link) return [link];
			if (range.collapsed) return [];
			return Array.from(element.querySelectorAll("a[href]")).filter(anchor => range.intersectsNode(anchor));
		}

		/** リンクの子を同じ位置へ移し、書式と画像を残してリンクだけを解除する。 */
		function unlink(range) {
			const links = linksIn(range);
			if (!links.length) return;
			range.setStartBefore(links[0]);
			range.setEndAfter(links.at(-1));
			for (const anchor of links) {
				while (anchor.firstChild) anchor.before(anchor.firstChild);
				anchor.remove();
			}
			if (selected?.localName === "img" && selected.isConnected) range.selectNode(selected);
			restore(range);
		}

		/** 新規タブの指定だけを切り替える。名前付きの表示先や既存の rel は維持する。 */
		function setBlank(anchor, blank) {
			const current = anchor.getAttribute("target")?.toLowerCase() === "_blank";
			if (blank === true && !current) {
				anchor.setAttribute("target", "_blank");
				if (!anchor.relList.contains("noopener")) anchor.relList.add("noopener");
			} else if (blank === false && current) anchor.removeAttribute("target");
		}

		/**
		 * 画像・コメント・書式要素を動かさず、表示文字列だけを差し替える。
		 * 書式が分かれていれば元の長さで振り分け、増えた分には最後の書式を使う。
		 */
		function renameLinks(links, text) {
			const nodes = links.flatMap(linkTexts);
			if (!nodes.length) {
				links[0].append(text);
				return;
			}
			let offset = 0;
			for (const node of nodes) {
				let end = node === nodes.at(-1) ? text.length : Math.min(offset + node.length, text.length);
				if (/[\uD800-\uDBFF]/.test(text[end - 1])) end++;
				const next = text.slice(offset, end);
				if (next !== node.data) node.data = next;
				offset = end;
			}
		}

		/**
		 * 既存の書式や段落をまたぐ選択範囲にはブラウザーのリンク作成を使う。
		 * input の途中結果を履歴に残さず、新しいリンクの表示先までまとめて同期する。
		 */
		function linkSelection(href, blank, text) {
			// 同じ URL の隣接リンクが自動結合され、選択外の文字まで変更されるのを防ぐ。
			const pending = "#" + marker;
			doc.removeEventListener("input", capture);
			try {
				doc.execCommand("createLink", false, pending);
			} finally {
				doc.addEventListener("input", capture);
			}
			const links = Array.from(doc.body.querySelectorAll('a[href="' + pending + '"]'));
			if (!links.length) return;
			for (const link of links) {
				link.setAttribute("href", href);
				setBlank(link, blank);
			}
			if (text != null) renameLinks(links, text);
			// 文字の差し替えでカーソルが隣のリンクに移らないよう、今回の範囲を選び直す。
			const range = doc.createRange();
			if (selected?.localName === "img" && selected.isConnected) range.selectNode(selected);
			else {
				range.setStart(links[0], 0);
				range.setEnd(links.at(-1), links.at(-1).childNodes.length);
			}
			restore(range);
		}

		/**
		 * リンク先の文字列または表示文字列・表示先を含む指定を受け取る。
		 * 不正な URL は変更前に拒否し、表示文字列の編集でも画像や書式を残す。
		 */
		function setLink(range, value) {
			const options = typeof value === "string" ? {href: value} : value;
			const href = options.href.trim();
			const anchor = selectedLink();
			// 複数リンクにまたがる選択では初期値が空なので、明示的な解除コマンドだけで解除する。
			if (!href) {
				if (anchor) unlink(range);
				return;
			}
			let protocol;
			try {
				protocol = new URL(href, base).protocol;
			} catch {
				protocol = "";
			}
			if (!["https:", "http:", "mailto:", "tel:"].includes(protocol)) {
				fail("linkError");
				return;
			}
			const text = typeof options.text === "string" && options.text !== selection().linkText ? options.text : null;
			if (!anchor) {
				splitSelection(index.parts, range);
				if (!range.collapsed) return linkSelection(href, options.blank, text);
			}
			const link = anchor || doc.createElement("a");
			if (link.getAttribute("href") !== href) link.setAttribute("href", href);
			setBlank(link, options.blank);
			if (anchor) {
				if (text != null) renameLinks([anchor], text);
			} else {
				link.append(text || href);
				range.insertNode(link);
				range.selectNodeContents(link);
				restore(range);
			}
		}

		/** 現在の子文書の選択範囲だけを操作する。失効した文書やプレビューは変更しない。 */
		function command(action, value) {
			if (preview || !doc) return;
			if (savedRange === false) return fail("selectText");
			const range = savedRange?.cloneRange() || doc.createRange();
			if (!doc.body.contains(range.commonAncestorContainer)) {
				range.selectNodeContents(doc.body);
				range.collapse(false);
			}
			restore(range);
			switch (action) {
			case "block":
				setBlock(range, value);
				break;
			case "bold":
			case "italic":
			case "underline":
			case "strike":
				if (!range.collapsed) splitSelection(index.parts, range);
				doc.execCommand(action === "strike" ? "strikeThrough" : action);
				break;
			case "color":
			case "highlight":
			case "size":
				if (range.collapsed) {
					fail("selectText");
					return;
				}
				if (action === "size") {
					if (Number(value) > 0) styleText(index, range, "fontSize", Number(value) + "px");
				} else if (/^#[\da-f]{6}$/i.test(value)) {
					styleText(index, range, action === "highlight" ? "backgroundColor" : "color", value);
				}
				restore(range);
				break;
			case "link":
				setLink(range, value);
				break;
			case "unlink":
				unlink(range);
				break;
			case "image":
				if (setImage(range, value)) restore(range);
				break;
			case "table":
			case "addRow":
			case "deleteRow":
			case "addColumn":
			case "deleteColumn": {
				let cell;
				if (action === "table") {
					const rows = Number(value.rows);
					const cols = Number(value.cols);
					if (![rows, cols].every(n => Number.isInteger(n) && n > 0) || rows * cols > 10000) {
						fail("tableSizeError");
						return;
					}
					cell = insertTable(doc, range, rows, cols);
				} else {
					const target = selected?.closest("th,td");
					if (!target) {
						fail("selectCell");
						return;
					}
					cell = editTable(target, action);
					if (!cell) {
						fail("tableError");
						return;
					}
				}
				range.selectNodeContents(cell);
				range.collapse(true);
				restore(range);
				break;
			}
			case "delete":
				if (!range.collapsed) range.deleteContents();
				else if (selected && selected !== doc.body && !selected.matches("td,th,tr,tbody,thead,tfoot")) {
					range.selectNode(selected);
					range.deleteContents();
				} else {
					fail("selectDelete");
					return;
				}
				restore(range);
				break;
			}
			capture();
		}

		/** プレビューではページ内移動とサイト内のパスだけを受け付ける。 */
		function click(event) {
			const anchor = event.target.closest("a,area");
			const href = anchor?.getAttribute("href") ?? anchor?.getAttribute("xlink:href");
			if (href != null) event.preventDefault();
			if (!preview) {
				if (event.target.localName === "img") {
					event.preventDefault();
					const range = doc.createRange();
					range.selectNode(event.target);
					restore(range);
				}
				capture();
				return;
			}
			if (!href) return;
			try {
				if (href.startsWith("#")) {
					const id = decodeURIComponent(href.slice(1));
					(doc.getElementById(id) || doc.getElementsByName(id)[0])?.scrollIntoView();
					return;
				}
				const url = new URL(href, base);
				if (url.origin === site && !url.username && !url.password) {
					const relative = decodeURIComponent(url.pathname.slice(1));
					if (!relative.startsWith("/") && !relative.includes("\\") && !relative.includes("\0") &&
						!relative.split("/").includes("..")) {
						events.open(relative);
						return;
					}
				}
			} catch {
				// URL として解釈できない文字列も外部へは渡さない。
			}
			fail("siteLinksOnly");
		}

		/** 親と子で履歴を分けないよう保存、取り消し、やり直しをシェルに渡す。 */
		function keydown(event) {
			if (event.isComposing || !event.ctrlKey || event.altKey || !["s", "z", "y"].includes(event.key.toLowerCase())) return;
			event.preventDefault();
			host.dispatchEvent(new KeyboardEvent("keydown", {
				key: event.key, code: event.code, ctrlKey: true, shiftKey: event.shiftKey,
				bubbles: true, cancelable: true
			}));
		}

		/** 再描画中に以前の読み込みが完了しても、現在のソースには反映しない。 */
		function render(next, baseUrl, readOnly) {
			observer?.disconnect();
			// クリック監視を設定する前にリンクやフォームが操作されるのを防ぐ。
			frame.inert = true;
			doc = index = selected = savedRange = pendingOffset = null;
			source = next;
			base = baseUrl || site + "/";
			preview = readOnly;
			const version = ++generation;
			const {tokens, html} = prepare(source, marker);
			frame.onload = () => {
				const loaded = frame.contentDocument;
				if (version !== generation || loaded?.head?.firstElementChild?.getAttribute(marker) !== String(version)) return;
				frame.onload = null;
				doc = loaded;
				doc.head.firstElementChild.removeAttribute(marker);
				index = indexDocument(doc, source, tokens, marker);
				for (const element of doc.querySelectorAll("[" + marker + "]")) element.removeAttribute(marker);
				doc.addEventListener("click", click, true);
				doc.addEventListener("keydown", keydown, true);
				for (const type of ["submit", "auxclick", "drop", "dragover"]) {
					doc.addEventListener(type, event => event.preventDefault(), true);
				}
				if (!preview) {
					theme();
					doc.body.contentEditable = "true";
					doc.body.spellcheck = false;
					observer = new MutationObserver(synchronize);
					observer.observe(doc.body, {childList: true, subtree: true, characterData: true, attributes: true});
					doc.addEventListener("selectionchange", capture);
					doc.addEventListener("input", capture);
					doc.addEventListener("paste", event => {
						event.preventDefault();
						const text = event.clipboardData?.getData("text/plain");
						if (text) doc.execCommand("insertText", false, text);
					});
				}
				void restoreHeader(loaded, () => version === generation && loaded === doc);
				frame.inert = false;
				if (pendingOffset != null) reveal(...pendingOffset);
			};
			frame.srcdoc = "<!doctype html><meta http-equiv=\"Content-Security-Policy\" " + marker + "=\"" +
				version + "\" content=\"" + policy + "\"><base href=\"" + escapeAttribute(base) + "\">" + html;
		}
		return {render, command, reveal, selection};
	};
})();
