//------------------------------------------------------------------------------
/*!
 * - ファイル: section.rs
 * - 概要: OneNote のドラッグ元を識別し、セクションをページ順に読み取る
 * - バージョン: 01.00.00
 * - 作成日: 2026/12/25
 * - 制作者: Shunji Ogawa
 * - 著作権: Copyright (c) 2026 EnterSystem CO.,LTD.
 *
 * ライセンス:
 * SPDX-License-Identifier: Apache-2.0
 * 本ファイルには Apache License, Version 2.0 が適用されます。
 * <https://www.apache.org/licenses/LICENSE-2.0>
 *
 * 会社名: EnterSystem
 */
//------------------------------------------------------------------------------

use super::*;
use quick_xml::{
	Reader,
	events::{BytesStart, Event},
};
use windows::Win32::{System::Com::CLSCTX_INPROC_SERVER, UI::Accessibility::*};

/// 右クリックは表示中、ドラッグ時はセクション名を照合します
pub(super) enum Item {
	/// 表示セクションを明示指定しました
	Current,
	/// UI Automation で取得した候補名と選択状態です
	Named(Vec<String>, bool),
}

//------------------------------------------------------------------------------
/** 操作元に属する部品だけをたどり、セクションとページを区別します */
//------------------------------------------------------------------------------
pub(super) fn identify(source: usize, (x, y): (i32, i32)) -> io::Result<Option<Item>> {
	if source == 0 {
		return Ok(Some(Item::Current));
	}
	// SAFETY: 作業 STA で対象フレームに属する要素のプロパティを読み、参照を同じスレッドで破棄する
	unsafe {
		let mut pid = 0;
		wm::GetWindowThreadProcessId(source as HWND, &mut pid);
		let api: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
		let walker = api.RawViewWalker()?;
		let Ok(mut element) = api.ElementFromPoint(windows::Win32::Foundation::POINT { x, y })
		else {
			return Ok(None);
		};
		for _ in 0..8 {
			if element.CurrentProcessId()? as u32 != pid {
				break;
			}
			let class = element.CurrentClassName()?.to_string();
			match class.as_str() {
				"NetUIRiffleTab" | "NetUIRiffleTabContainer" => return Ok(None),
				"NetUINavBarTreeViewItem" | "NetUISectionTab" => {
					if let Ok(pattern) = element
						.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
							UIA_ExpandCollapsePatternId,
						)
						&& pattern.CurrentExpandCollapseState()? != ExpandCollapseState_LeafNode
					{
						return Err(io::Error::other(
							"セクション グループやノートブックは取り込めません。",
						));
					}
					let selected = element
						.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
							UIA_SelectionItemPatternId,
						)
						.and_then(|p| p.CurrentIsSelected())
						.is_ok_and(|b| b.as_bool());
					let mut names = vec![element.CurrentName()?.to_string()];
					if let Ok(value) = element
						.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
						.and_then(|p| p.CurrentValue())
					{
						names.push(value.to_string())
					}
					names.retain(|s| !s.trim().is_empty());
					return Ok(Some(Item::Named(names, selected)));
				}
				"NetUINotebookScrollView" | "NetUINavBarAddSectionTreeViewItem" => {
					return Err(missing());
				}
				_ => {}
			}
			let Ok(parent) = walker.GetParentElement(&element) else {
				break;
			};
			element = parent;
		}
	}
	Ok(None)
}

//------------------------------------------------------------------------------
/** 項目を一意に識別できないときは別のページを取得せず、再操作を案内します */
//------------------------------------------------------------------------------
fn missing() -> io::Error {
	io::Error::other(
		"セクションを特定できません。OneNote で対象を開き、ツリーの右クリックから表示セクションを取り込んでください。",
	)
}

//------------------------------------------------------------------------------
/** OneNote の階層 XML から指定の属性を復号します */
//------------------------------------------------------------------------------
fn attr(e: &BytesStart<'_>, key: &str) -> io::Result<String> {
	let a = e
		.try_get_attribute(key)
		.map_err(io::Error::other)?
		.ok_or_else(missing)?;
	Ok(a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
		.map_err(io::Error::other)?
		.into_owned())
}

//------------------------------------------------------------------------------
/** セクション一覧またはページ一覧の ID と名前を表示順に取得します。ロック中は失敗します */
//------------------------------------------------------------------------------
fn rows(xml: &str, tag: &str) -> io::Result<Vec<(String, String)>> {
	let mut r = Reader::from_str(xml);
	let mut out = vec![];
	let mut root_section = true;
	loop {
		match r.read_event().map_err(io::Error::other)? {
			Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == tag => {
				let id = attr(&e, "ID")?;
				if id.is_empty() {
					return Err(missing());
				}
				if tag == "Section"
					&& root_section
					&& attr(&e, "locked").is_ok_and(|v| v == "true" || v == "1")
				{
					return Err(io::Error::other(
						"OneNote でセクションのロックを解除してください。",
					));
				}
				let name = if tag == "Page"
					&& e.try_get_attribute("name")
						.map_err(io::Error::other)?
						.is_none()
				{
					String::new()
				} else {
					attr(&e, "name")?
				};
				out.push((id, name));
			}
			Event::Start(_) => root_section = false,
			Event::Eof => break,
			_ => {}
		}
	}
	Ok(out)
}

//------------------------------------------------------------------------------
/** 同一 STA の OneNote で指定ノード以下の階層を読み取ります */
//------------------------------------------------------------------------------
fn hierarchy(app: &Application, id: &BSTR, scope: i32) -> io::Result<String> {
	if id.is_empty() {
		return Err(missing());
	}
	let mut xml = BSTR::new();
	// SAFETY: 有効な IApplication と BSTR を呼び出し中保持し、xs2013 を指定する
	unsafe { (app.vtable().hierarchy)(app.as_raw(), id.as_ptr(), scope, &mut xml, 2).ok()? }
	String::from_utf16(&xml).map_err(io::Error::other)
}

//------------------------------------------------------------------------------
/** 表示中または同じノートブックで名前が一意のセクションを解決します */
//------------------------------------------------------------------------------
fn resolve(app: &Application, window: &PageWindow, item: Item) -> io::Result<BSTR> {
	let mut id = BSTR::new();
	// SAFETY: 表示ウィンドウのプロパティを同一 STA 内で照会する
	unsafe { (window.vtable().section)(window.as_raw(), &mut id).ok()? }
	let Item::Named(names, selected) = item else {
		return Ok(id);
	};
	if selected && !id.is_empty() {
		return Ok(id);
	}
	let mut notebook = BSTR::new();
	// SAFETY: 同じ表示ウィンドウのノートブック識別子だけを取得する
	unsafe { (window.vtable().notebook)(window.as_raw(), &mut notebook).ok()? }
	let mut matches = rows(&hierarchy(app, &notebook, 3)?, "Section")?
		.into_iter()
		.filter(|(_, name)| names.contains(name));
	let (key, _) = matches.next().ok_or_else(missing)?;
	if matches.next().is_some() {
		return Err(missing());
	}
	Ok(BSTR::from(key.as_str()))
}

//------------------------------------------------------------------------------
/** セクション名に続き各ページを長さ付きで返します。取得できないページがあれば全体を中止します */
//------------------------------------------------------------------------------
pub(super) fn collect(app: &Application, window: &PageWindow, item: Item) -> io::Result<String> {
	use std::fmt::Write;
	let id = resolve(app, window, item)?;
	let xml = hierarchy(app, &id, 4)?;
	let sections = rows(&xml, "Section")?;
	let [(key, name)] = sections.as_slice() else {
		return Err(missing());
	};
	if key != &id.to_string() || name.trim().is_empty() {
		return Err(missing());
	}
	let pages = rows(&xml, "Page")?;
	let mut out = format!("SECTION\n{}\n{name}", name.len());
	for (key, title) in pages {
		let page = content(app, &BSTR::from(key.as_str()))?;
		if out.len() + page.len() + title.len() + 64 > LIMIT {
			return Err(io::Error::other(
				"セクションが大きすぎます。ページ単位で取り込んでください。",
			));
		}
		write!(out, "{}\n{title}{}\n{page}", title.len(), page.len()).map_err(io::Error::other)?;
	}
	Ok(out)
}
