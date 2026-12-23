/*!
 * サイト構造の解析。01.00.00  2026/12/19
 * 開いたページは編集内容を優先し、残りは小分けにして取得します。
 */
(() => {
	"use strict";
	const origin = "https://site.hayate.invalid";
	const cache = new Map();
	let generation = 0;
	window.resetSiteGraph = () => { generation++; cache.clear(); };
	/** URLの予約文字を含むファイル名も仮想ホスト上の同じ項目に対応付ける。 */
	const url = path => origin + "/" + path.split("/").map(encodeURIComponent).join("/");
	/** サイト内の参照だけを取り出す。解析用の要素は表示DOMに追加しない。 */
	function page(path, text, files) {
		const template = document.createElement("template");
		template.innerHTML = text;
		const doc = template.content;
		const links = new Set(), assets = new Set();
		let base = url(path);
		try { base = new URL(doc.querySelector("base[href]")?.getAttribute("href") || "", base); } catch {}
		for (const el of doc.querySelectorAll("[src],a[href],area[href],link[href],video[poster]")) {
			const ref = el.getAttribute("src") || el.getAttribute("href") || el.getAttribute("poster");
			if (!ref || ref.startsWith("#")) continue;
			try {
				const target = new URL(ref, base);
				if (target.origin !== origin) continue;
				let name = decodeURIComponent(target.pathname.slice(1));
				const directory = name && !name.endsWith("/") ? name + "/" : name;
				if (!name || name.endsWith("/") || (!files.has(name.toLowerCase()) && (files.has((directory + "index.html").toLowerCase()) || files.has((directory + "index.htm").toLowerCase())))) {
					name = directory + (!files.has((directory + "index.html").toLowerCase()) && files.has((directory + "index.htm").toLowerCase()) ? "index.htm" : "index.html");
				}
				name = files.get(name.toLowerCase()) || name;
				if (el.matches("a,area") && /\.html?$/i.test(name)) links.add(name);
				else assets.add(name);
			} catch { /* 不正なURLは他の参照を妨げない。 */ }
		}
		const title = doc.querySelector("title")?.textContent.trim() || path.split("/").pop();
		return {path, title, links:[...links], assets:[...assets]};
	}
	/** 未編集ページは参照結果だけを保持し、解析中の画面変更で古い作業を打ち切る。 */
	window.siteGraph = async (files, index, overrides) => {
		const ticket = ++generation;
		const known = new Map(files.map(f => [f.toLowerCase(), f]));
		const pages = [], missing = new Set();
		const paths = [index, ...files.filter(f => f !== index && /\.html?$/i.test(f))];
		for (let i = 0; i < paths.length; i++) {
			if (ticket !== generation) return {pages:[],missing:[]};
			const path = paths[i];
			let result = cache.get(path);
			if (overrides.has(path)) {
				result = page(path, overrides.get(path), known);
				cache.delete(path);
			} else if (!result) {
				try {
					const response = await fetch(url(path), {cache:"no-store", credentials:"omit"});
					if (!response.ok || Number(response.headers.get("content-length")) > 8388608) throw Error();
					const data = await response.arrayBuffer();
					if (data.byteLength > 8388608) throw Error();
					const encoding = /charset\s*=\s*["']?([\w-]+)/i.exec(new TextDecoder().decode(data.slice(0,1024)))?.[1];
					result = page(path, new TextDecoder(encoding || "utf-8").decode(data), known);
					cache.set(path, result);
				} catch {
					result = {path,title:path,links:[],assets:[]};
				}
			}
			pages.push(result);
			for (const name of [...result.links, ...result.assets]) if (!known.has(name.toLowerCase())) missing.add(name);
			if (i % 16 === 15) await new Promise(resolve => setTimeout(resolve, 0));
		}
		return {pages,missing:[...missing]};
	};
})();
