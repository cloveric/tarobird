//! /tree
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use tb_js::json::ValueExt;
use tb_js::string::{is_space, join_present, trim};
use tb_js::{Res, Value};

use super::select::{ListItem, PickInput, SingleAnswer, ask, chosen, listing, pick};
use super::session::select_by_argument;
use super::{NARROW_ROUNDS, PiCommandChoice, PiCommandQuestion, PiCommandText, Reply, Run, one_line};
use crate::pi_native_types::{PiNativeTree, PiNativeTreeNode, PiTreeNavigation};

struct TreePoint<'a> {
    node: &'a PiNativeTreeNode,
    depth: usize,
    mark: &'static str,
}

const TREE_FILTERS: [&str; 5] = ["default", "no-tools", "user-only", "labeled-only", "all"];
/// Bookkeeping entries Pi's tree hides in its default view (tree-selector.ts:359-367).
const TREE_SETTINGS_ENTRIES: [&str; 6] = ["label", "context_edit", "custom", "model_change", "thinking_level_change", "session_info"];

struct TreeSettings {
    filter: &'static str,
    skip_summary_prompt: bool,
}

/// Pi's own tree settings: `treeFilterMode` (default "default") and `branchSummary.skipPrompt` (default false).
async fn tree_settings(run: &Run) -> TreeSettings {
    let settings = match &run.context.read_native_settings {
        // Pi's defaults when it fails.
        Some(read) => read().await.unwrap_or_default(),
        None => Default::default(),
    };
    let mode = settings.get("treeFilterMode").and_then(Value::as_str);
    TreeSettings {
        filter: TREE_FILTERS.into_iter().find(|filter| Some(*filter) == mode).unwrap_or("default"),
        skip_summary_prompt: settings.get("branchSummary").and_then(|summary| summary.bool_prop("skipPrompt")) == Some(true),
    }
}

/// What Pi's tree selector lists (tree-selector.ts:342-390).
fn is_visible(tree: &PiNativeTree, node: &PiNativeTreeNode, filter: &str) -> bool {
    let message_of = |role: &str| node.kind == "message" && node.role.as_deref() == Some(role);
    // A reply that only called tools carries no text; Pi hides it unless it is the current position or failed (the preview then says so).
    if node.kind == "usage" || (message_of("assistant") && Some(&node.id) != tree.leaf_id.as_ref() && node.preview.is_empty()) {
        return false;
    }
    let bookkeeping = TREE_SETTINGS_ENTRIES.contains(&node.kind.as_str());
    match filter {
        "user-only" => message_of("user"),
        "no-tools" => !bookkeeping && !message_of("toolResult"),
        "labeled-only" => node.label.is_some(),
        "all" => true,
        _ => !bookkeeping,
    }
}

/// What every listed point needs from the whole tree, worked out once. The
/// listing used to rebuild the id index and walk to the root again for every
/// entry, which made `/tree` quadratic in the length of the session.
struct TreeShape<'a> {
    tree: &'a PiNativeTree,
    by_id: HashMap<&'a str, usize>,
    on_path: HashSet<&'a str>,
    /// Ancestors that branch, for the entries counted so far.
    known: RefCell<HashMap<usize, usize>>,
}

impl<'a> TreeShape<'a> {
    fn new(tree: &'a PiNativeTree) -> Self {
        let by_id = tree.nodes.iter().enumerate().map(|(index, node)| (node.id.as_str(), index)).collect();
        let mut shape = Self { tree, by_id, on_path: HashSet::new(), known: RefCell::default() };
        let mut cursor = tree.leaf_id.as_deref().filter(|leaf| !leaf.is_empty()).and_then(|leaf| shape.by_id.get(leaf).copied());
        while let Some(index) = cursor {
            // Coming back to an entry means a parent cycle.
            if !shape.on_path.insert(&tree.nodes[index].id) {
                break;
            }
            cursor = shape.parent(index);
        }
        shape
    }

    fn parent(&self, index: usize) -> Option<usize> {
        let parent = self.tree.nodes[index].parent_id.as_deref().filter(|parent| !parent.is_empty())?;
        self.by_id.get(parent).copied()
    }

    fn branches(&self, index: usize) -> usize {
        usize::from(self.tree.nodes[index].child_ids.len() > 1)
    }

    /// Ancestors that branch, by the bounded walk to the root: right for any data, a parent cycle included.
    fn walk(&self, index: usize) -> usize {
        let mut depth = 0;
        let mut cursor = self.parent(index);
        for _ in 0..=self.tree.nodes.len() {
            let Some(index) = cursor else { break };
            depth += self.branches(index);
            cursor = self.parent(index);
        }
        depth
    }

    fn depth(&self, node: usize) -> usize {
        let mut known = self.known.borrow_mut();
        // Climb to the nearest ancestor already counted (or to a root), then count back down that chain.
        let (mut chain, mut climbed) = (Vec::new(), HashSet::new());
        let (mut cursor, mut above) = (Some(node), 0);
        while let Some(index) = cursor {
            if let Some(counted) = known.get(&index) {
                above = counted + self.branches(index);
                break;
            }
            // A parent cycle is not a tree. Count such an entry the long way, exactly as before, and remember nothing.
            if !climbed.insert(index) {
                return self.walk(node);
            }
            chain.push(index);
            cursor = self.parent(index);
        }
        for index in chain.into_iter().rev() {
            known.insert(index, above);
            above += self.branches(index);
        }
        known.get(&node).copied().unwrap_or(0)
    }

    fn point(&self, run: &Run, index: usize) -> TreePoint<'a> {
        let node = &self.tree.nodes[index];
        let mark = if Some(&node.id) == self.tree.leaf_id.as_ref() {
            run.t.tree_leaf
        } else if self.on_path.contains(node.id.as_str()) {
            run.t.tree_on_branch
        } else {
            run.t.tree_other_branch
        };
        TreePoint { node, depth: self.depth(index).min(6), mark }
    }

    /// Newest first. An empty result stays empty, as in Pi's selector; an exact id still reaches any entry (`target`).
    fn points(&self, run: &Run, filter: &str) -> Vec<TreePoint<'a>> {
        let nodes = &self.tree.nodes;
        // Counted in append order, as the original does, so every chain that is climbed is short.
        let mut points: Vec<_> = (0..nodes.len()).filter(|index| is_visible(self.tree, &nodes[*index], filter)).map(|index| self.point(run, index)).collect();
        points.reverse();
        points
    }

    /// A position in the list shown, or the exact id of any entry Pi can navigate to, listed or not.
    fn target(&self, run: &Run, points: &[TreePoint<'a>], token: &str) -> Option<TreePoint<'a>> {
        if let Some(TreePoint { node, depth, mark }) = select_by_argument(points, |point| &point.node.id, token) {
            return Some(TreePoint { node, depth: *depth, mark });
        }
        let index = self.tree.nodes.iter().position(|node| node.id == token && node.kind != "usage")?;
        Some(self.point(run, index))
    }
}

fn tree_label(point: &TreePoint) -> String {
    let line = one_line(&point.node.preview, 80);
    format!("{}{}", "· ".repeat(point.depth), if line.is_empty() { &point.node.kind } else { &line })
}

fn tree_description(run: &Run, point: &TreePoint) -> String {
    let node = point.node;
    let kind = if node.kind == "message" { node.role.as_deref().filter(|role| *role != "user") } else { Some(node.kind.as_str()) };
    let kind = kind.filter(|kind| !kind.is_empty()).map(run.t.tree_kind).unwrap_or_default();
    let label = node.label.as_ref().filter(|label| !label.is_empty()).map(|label| format!("[{}]", one_line(label, 40))).unwrap_or_default();
    join_present(&[kind, label, point.mark.to_owned()], " · ")
}

struct Summary {
    summarize: bool,
    custom_instructions: Option<String>,
}

impl Summary {
    const NONE: Self = Self { summarize: false, custom_instructions: None };
}

async fn summary_choice(run: &Run) -> Res<Option<Summary>> {
    let t = run.t;
    // Same three choices as the terminal; cancelling the instructions returns to them (interactive-mode.ts:5784-5803).
    for _ in 0..NARROW_ROUNDS {
        let question = PiCommandQuestion {
            title: t.tree_summary_title.to_owned(),
            message: Some(t.tree_summary_message.to_owned()),
            options: vec![
                PiCommandChoice::new(t.tree_summary_no, "no"),
                PiCommandChoice::new(t.tree_summary_yes, "yes"),
                PiCommandChoice::new(t.tree_summary_custom, "custom"),
            ],
            ..PiCommandQuestion::default()
        };
        let SingleAnswer::Value(value) = ask(run, question).await? else { return Ok(None) };
        match value.as_str() {
            "no" => return Ok(Some(Summary::NONE)),
            "yes" => return Ok(Some(Summary { summarize: true, custom_instructions: None })),
            "custom" => {}
            _ => return Ok(None),
        }
        let question = PiCommandQuestion {
            title: t.tree_summary_instructions.to_owned(),
            text: Some(PiCommandText { multiline: Some(true), ..PiCommandText::default() }),
            ..PiCommandQuestion::default()
        };
        if let SingleAnswer::Text(text) = ask(run, question).await?
            && !trim(&text).is_empty()
        {
            return Ok(Some(Summary { summarize: true, custom_instructions: Some(trim(&text).to_owned()) }));
        }
    }
    Ok(None)
}

pub(super) async fn tree_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let loaded = async {
        let tree = run.start(|controls, id| Box::pin(async move { controls.get_tree(&id).await }));
        let settings = async { Ok(tree_settings(run).await) };
        futures_util::try_join!(tree, settings)
    };
    let (tree, settings) = run.call(loaded).await?;
    let shape = TreeShape::new(&tree);
    let points = shape.points(run, settings.filter);
    if tree.nodes.iter().all(|node| node.kind == "usage") {
        return Ok(Reply::new(t.tree_none));
    }
    let words: Vec<&str> = args.split(is_space).filter(|word| !word.is_empty()).collect();
    if points.is_empty() && words.is_empty() {
        return Ok(Reply::new((t.tree_none_filtered)(settings.filter)));
    }

    if words.first() == Some(&"label") {
        let Some(target) = words.get(1).and_then(|token| shape.target(run, &points, token)) else {
            return Ok(Reply::new(t.rejected_not_found));
        };
        let label = words[2..].join(" ");
        run.call(run.controls().set_label(run.session_id(), &target.node.id, (!label.is_empty()).then_some(&label))).await?;
        return Ok(Reply::new(if label.is_empty() { t.tree_label_cleared.to_owned() } else { (t.tree_label_set)(&label) }));
    }

    let mut summary = None;
    let target = if let Some(token) = words.first() {
        let Some(target) = shape.target(run, &points, token) else { return Ok(Reply::new(t.rejected_not_found)) };
        if words.get(1).is_some_and(|word| word.to_lowercase() == "summarize") {
            let instructions = words[2..].join(" ");
            summary = Some(Summary { summarize: true, custom_instructions: (!instructions.is_empty()).then_some(instructions) });
        }
        target.node
    } else if run.context.ask.is_none() {
        let lines = points.iter().enumerate().map(|(index, point)| format!("{}. {}{}", index + 1, tree_label(point), (t.mark)(&tree_description(run, point))));
        return Ok(Reply::new([t.tree_list_header, &listing(run, lines), t.tree_list_hint].join("\n")));
    } else {
        let items = points
            .iter()
            .map(|point| ListItem {
                choice: PiCommandChoice::new(tree_label(point), &point.node.id).described(Some(tree_description(run, point))),
                search: format!("{}\n{}\n{}", point.node.preview, point.node.label.as_deref().unwrap_or_default(), point.node.id).to_lowercase(),
                item: point.node,
            })
            .collect();
        let picked = pick(run, PickInput { title: t.tree_title, message: t.tree_message, placeholder: t.tree_placeholder, items }).await?;
        match chosen(run, picked) {
            Ok(node) => node,
            Err(reply) => return Ok(reply),
        }
    };
    if Some(&target.id) == tree.leaf_id.as_ref() {
        return Ok(Reply::new(t.tree_already));
    }
    let summary = match summary {
        Some(summary) => summary,
        // Pi skips the question when the owner chose that (interactive-mode.ts:5782).
        None if settings.skip_summary_prompt || run.context.ask.is_none() => Summary::NONE,
        None => match summary_choice(run).await? {
            Some(summary) => summary,
            None => return Ok(Reply::new(t.cancelled)),
        },
    };
    let input = PiTreeNavigation { target_id: target.id.clone(), summarize: summary.summarize, custom_instructions: summary.custom_instructions, label: None };
    let result = run.call(run.controls().navigate_tree(run.session_id(), input)).await?;
    Ok(Reply::new(if result.cancelled { t.tree_cancelled.to_owned() } else { (t.tree_done)(result.editor_text.as_deref().unwrap_or_default()) }))
}
