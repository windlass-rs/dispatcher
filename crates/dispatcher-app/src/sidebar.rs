//! The workspace tree: folders and requests with method chips, from the
//! `tree` that `workspace.open` returns, a filter over it, and an empty
//! state for a workspace without requests.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use dispatcher_core::TreeNode;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use windlass_ui::{
    button::{primary_button, secondary_button},
    caption::section_label,
    chip::count,
    theme::{self, TextScale as _},
};

use crate::ui::{
    self, Button, ButtonVariants as _, IconName, Input, InputEvent, InputState, ListItem,
    Sizable as _, TreeEvent, TreeItem, TreeState,
};

/// What the sidebar asks of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    /// The user selected a request (by click or keyboard).
    RequestSelected(SharedString),
    /// The user pressed "New request".
    NewRequest,
    /// The empty state's "Import cURL from clipboard".
    ImportCurl,
}

pub struct Sidebar {
    /// The workspace the tree shows, keying `collapsed`.
    workspace_id: Option<String>,
    /// The folders (`dir:<path>` ids) the user collapsed, per workspace, for
    /// this session. Folders start expanded, so only collapses are kept.
    collapsed: HashMap<String, HashSet<SharedString>>,
    tree: Entity<TreeState>,
    /// The method of each request row, by tree item id. Folders are absent.
    methods: Rc<HashMap<SharedString, String>>,
    /// The number of requests under each folder, by tree item id.
    counts: Rc<HashMap<SharedString, usize>>,
    selected: Option<SharedString>,
    /// The tree as last set, rebuilt when the filter changes.
    nodes: Vec<TreeNode>,
    /// Requests in the workspace (unfiltered).
    total: usize,
    filter: Entity<InputState>,
    _filter_changed: Subscription,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        let filter = ui::text_input("Filter requests", "", window, cx);
        let filter_changed = cx.subscribe(&filter, |this: &mut Self, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.rebuild(cx);
            }
        });
        // TreeState has no selection event; it notifies on every change, so
        // compare against the last selection we reported.
        cx.observe(&tree, |this: &mut Self, tree, cx| {
            let selected = tree.read(cx).selected_item().map(|item| item.id.clone());
            if selected != this.selected {
                this.selected.clone_from(&selected);
                if let Some(id) = selected.filter(|id| this.methods.contains_key(id)) {
                    cx.emit(SidebarEvent::RequestSelected(id));
                }
            }
        })
        .detach();
        cx.subscribe(&tree, |this: &mut Self, _, event: &TreeEvent, cx| {
            // A filtered tree is expanded to show its matches: not the
            // user's layout.
            if !this.query(cx).is_empty() {
                return;
            }
            let Some(collapsed) = this.collapsed_mut() else {
                return;
            };
            match event {
                TreeEvent::Collapsed(id) => {
                    collapsed.insert(id.clone());
                }
                TreeEvent::Expanded(id) => {
                    collapsed.remove(id);
                }
            }
        })
        .detach();
        Self {
            workspace_id: None,
            collapsed: HashMap::new(),
            tree,
            methods: Rc::new(HashMap::new()),
            counts: Rc::new(HashMap::new()),
            selected: None,
            nodes: Vec::new(),
            total: 0,
            filter,
            _filter_changed: filter_changed,
        }
    }

    fn query(&self, cx: &App) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }

    fn collapsed_mut(&mut self) -> Option<&mut HashSet<SharedString>> {
        let id = self.workspace_id.clone()?;
        Some(self.collapsed.entry(id).or_default())
    }

    /// Replaces the tree, keeping the selection if the request still exists
    /// and the folders the user collapsed (folders that are gone are
    /// forgotten; new ones start expanded).
    pub fn set_tree(
        &mut self,
        workspace_id: &str,
        _workspace_name: &str,
        nodes: &[TreeNode],
        cx: &mut Context<Self>,
    ) {
        self.workspace_id = Some(workspace_id.to_owned());
        let collapsed = self.collapsed.entry(workspace_id.to_owned()).or_default();
        retain_present(collapsed, &folder_ids(nodes));
        self.nodes = nodes.to_vec();
        self.total = count_requests(nodes);
        self.rebuild(cx);
    }

    /// Rebuilds the tree's rows from the last nodes and the filter.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let filtered;
        let (nodes, collapsed) = if query.is_empty() {
            let collapsed = self.collapsed_mut().map(|c| c.clone()).unwrap_or_default();
            (self.nodes.as_slice(), collapsed)
        } else {
            filtered = filter_nodes(&self.nodes, &query);
            (filtered.as_slice(), HashSet::new())
        };
        let mut methods = HashMap::new();
        let mut counts = HashMap::new();
        let items = tree_items(nodes, &collapsed, &mut methods, &mut counts);
        let keep = self.selected.clone().filter(|id| methods.contains_key(id));
        self.methods = Rc::new(methods);
        self.counts = Rc::new(counts);
        // Set before the tree notifies, so re-selecting the same row is not
        // reported as a new selection.
        self.selected.clone_from(&keep);
        self.tree.update(cx, |tree, cx| {
            tree.set_items(items, cx);
            let ix = keep.as_ref().and_then(|id| tree.index_of(id));
            tree.set_selected_index(ix, cx);
        });
        cx.notify();
    }

    /// Selects the request with `id`, as if the user had clicked it.
    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        self.tree.update(cx, |tree, cx| {
            let ix = tree.index_of(&SharedString::from(id.to_owned()));
            tree.set_selected_index(ix, cx);
        });
    }

    /// The ids of the folders the user collapsed in the open workspace.
    #[cfg(test)]
    pub fn collapsed_folders(&self) -> Vec<SharedString> {
        let mut ids: Vec<_> = self
            .workspace_id
            .as_ref()
            .and_then(|id| self.collapsed.get(id))
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// Whether the folder with tree id `id` is expanded, `None` when the
    /// tree shows no such folder.
    #[cfg(test)]
    pub fn folder_expanded(&self, id: &str, cx: &App) -> Option<bool> {
        let tree = self.tree.read(cx);
        let ix = tree.index_of(&SharedString::from(id.to_owned()))?;
        tree.entry(ix).map(|entry| entry.is_expanded())
    }

    /// Selects the folder row with tree id `id` and focuses the tree, so
    /// key presses reach it as they would after a click.
    #[cfg(test)]
    pub fn focus_folder(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.tree.update(cx, |tree, cx| {
            let ix = tree.index_of(&SharedString::from(id.to_owned()));
            tree.set_selected_index(ix, cx);
            tree.focus(window, cx);
        });
    }

    /// The labels of the visible rows, top to bottom.
    #[cfg(test)]
    pub fn row_labels(&self, cx: &App) -> Vec<String> {
        let tree = self.tree.read(cx);
        (0..)
            .map_while(|ix| tree.entry(ix))
            .map(|entry| entry.item().label.to_string())
            .collect()
    }

    /// The id of the selected tree row.
    #[cfg(test)]
    pub fn selected_row(&self, cx: &App) -> Option<SharedString> {
        self.tree
            .read(cx)
            .selected_item()
            .map(|item| item.id.clone())
    }

    #[cfg(test)]
    pub fn request_ids(&self) -> Vec<SharedString> {
        let mut ids: Vec<_> = self.methods.keys().cloned().collect();
        ids.sort();
        ids
    }
}

/// The tree id of the folder at `path`. Folder ids get a prefix that
/// request ids can't contain, so a folder and a request never share an id.
fn folder_id(path: &str) -> SharedString {
    format!("dir:{path}").into()
}

/// Every folder id in `nodes`, at any depth.
fn folder_ids(nodes: &[TreeNode]) -> HashSet<SharedString> {
    let mut ids = HashSet::new();
    let mut stack: Vec<&TreeNode> = nodes.iter().collect();
    while let Some(node) = stack.pop() {
        if let TreeNode::Folder { path, children, .. } = node {
            ids.insert(folder_id(path));
            stack.extend(children);
        }
    }
    ids
}

/// Forgets collapsed folders that are no longer in the tree, so a folder
/// that comes back later (or a new one at that path) starts expanded.
fn retain_present(collapsed: &mut HashSet<SharedString>, present: &HashSet<SharedString>) {
    collapsed.retain(|id| present.contains(id));
}

/// The number of requests in `nodes`, at any depth.
fn count_requests(nodes: &[TreeNode]) -> usize {
    nodes
        .iter()
        .map(|node| match node {
            TreeNode::Request { .. } => 1,
            TreeNode::Folder { children, .. } => count_requests(children),
        })
        .sum()
}

/// The requests whose name, id or method contains `query` (lowercase),
/// with the folders leading to them; a folder whose name matches keeps
/// everything in it.
fn filter_nodes(nodes: &[TreeNode], query: &str) -> Vec<TreeNode> {
    nodes
        .iter()
        .filter_map(|node| match node {
            TreeNode::Request { id, name, method } => {
                let hit = name.to_lowercase().contains(query)
                    || id.to_string().to_lowercase().contains(query)
                    || method.as_str().to_lowercase() == query;
                hit.then(|| node.clone())
            }
            TreeNode::Folder {
                name,
                path,
                order,
                children,
            } => {
                if name.to_lowercase().contains(query) {
                    return Some(node.clone());
                }
                let children = filter_nodes(children, query);
                (!children.is_empty()).then(|| TreeNode::Folder {
                    name: name.clone(),
                    path: path.clone(),
                    order: order.clone(),
                    children,
                })
            }
        })
        .collect()
}

fn tree_items(
    nodes: &[TreeNode],
    collapsed: &HashSet<SharedString>,
    methods: &mut HashMap<SharedString, String>,
    counts: &mut HashMap<SharedString, usize>,
) -> Vec<TreeItem> {
    nodes
        .iter()
        .map(|node| match node {
            TreeNode::Folder {
                name,
                path,
                children,
                ..
            } => {
                let id = folder_id(path);
                let expanded = !collapsed.contains(&id);
                counts.insert(id.clone(), count_requests(children));
                TreeItem::new(id, name.clone())
                    .expanded(expanded)
                    .children(tree_items(children, collapsed, methods, counts))
            }
            TreeNode::Request { id, name, method } => {
                let id: SharedString = id.to_string().into();
                methods.insert(id.clone(), method.as_str().to_owned());
                TreeItem::new(id, name.clone())
            }
        })
        .collect()
}

impl Sidebar {
    /// What a workspace without requests shows: how to make the first.
    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        ui::v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(theme::SPACE_12)
            .p(theme::SPACE_16)
            .child(
                ui::Icon::new(IconName::Inbox)
                    .size(px(18.))
                    .text_color(theme::TEXT_3),
            )
            .child(
                div()
                    .text_center()
                    .text_color(theme::TEXT_2)
                    .child("No requests yet"),
            )
            .child(
                primary_button("sidebar-create", "Create a request").on_click(cx.listener(
                    |_, _, _, cx| {
                        cx.emit(SidebarEvent::NewRequest);
                    },
                )),
            )
            .child(
                secondary_button("sidebar-import-curl", "Import cURL from clipboard").on_click(
                    cx.listener(|_, _, _, cx| {
                        cx.emit(SidebarEvent::ImportCurl);
                    }),
                ),
            )
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let methods = self.methods.clone();
        let counts = self.counts.clone();
        let filtering = !self.query(cx).is_empty();
        let shown = methods.len();
        let total_label = if filtering {
            format!("{shown}/{}", self.total)
        } else {
            self.total.to_string()
        };
        let body = if self.total == 0 {
            self.render_empty(cx).into_any_element()
        } else if shown == 0 {
            div()
                .flex_1()
                .p(theme::SPACE_16)
                .text_center()
                .text_color(theme::TEXT_3)
                .child("No requests match the filter")
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .px(theme::SPACE_6)
                .child(ui::tree(
                    &self.tree,
                    move |ix, entry, selected, _window, _cx| {
                        let item = entry.item();
                        let folder_count = counts.get(&item.id).copied();
                        let leading = match methods.get(&item.id) {
                            Some(method) => ui::method_chip(method).into_any_element(),
                            None => ui::Icon::new(if entry.is_expanded() {
                                IconName::FolderOpen
                            } else {
                                IconName::Folder
                            })
                            .size(px(14.))
                            .text_color(theme::TEXT_3)
                            .into_any_element(),
                        };
                        ListItem::new(ix)
                            .w_full()
                            .h(px(30.))
                            .rounded(theme::RADIUS_SM)
                            .px(theme::SPACE_8)
                            .pl(px(14.) * entry.depth() + theme::SPACE_8)
                            .child(
                                ui::h_flex()
                                    .w_full()
                                    .gap(theme::SPACE_8)
                                    .text_size(theme::TEXT_BODY)
                                    .text_color(if selected { theme::TEXT } else { theme::TEXT_2 })
                                    .child(leading)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .child(item.label.clone()),
                                    )
                                    .children(folder_count.map(|n| count(n.to_string(), false))),
                            )
                    },
                ))
                .into_any_element()
        };
        ui::v_flex()
            .size_full()
            .bg(theme::BG)
            .text_body()
            .child(
                ui::h_flex()
                    .h(px(40.))
                    .pl(theme::SPACE_16)
                    .pr(theme::SPACE_8)
                    .gap(theme::SPACE_8)
                    .flex_none()
                    .child(section_label("Requests"))
                    .child(count(total_label, false))
                    .child(div().flex_1())
                    .child(
                        Button::new("new-request")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip("New request")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(SidebarEvent::NewRequest);
                            })),
                    ),
            )
            .when(self.total > 0, |col| {
                col.child(
                    div()
                        .id("sidebar-filter")
                        .flex_none()
                        .px(theme::SPACE_10)
                        .pb(theme::SPACE_8)
                        .child(
                            Input::new(&self.filter)
                                .small()
                                .prefix(ui::Icon::new(IconName::Search).xsmall())
                                .cleanable(true),
                        ),
                )
            })
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use dispatcher_core::{Method, RequestId};

    use super::*;

    fn request(id: &str) -> TreeNode {
        TreeNode::Request {
            id: RequestId::new(id).unwrap(),
            name: id.to_owned(),
            method: Method::get(),
        }
    }

    fn folder(path: &str, children: Vec<TreeNode>) -> TreeNode {
        TreeNode::Folder {
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            path: path.to_owned(),
            order: Vec::new(),
            children,
        }
    }

    fn tree() -> Vec<TreeNode> {
        vec![
            folder(
                "users",
                vec![
                    folder("users/admin", vec![request("users/admin/ban")]),
                    request("users/list"),
                ],
            ),
            request("health"),
        ]
    }

    fn set(ids: &[&str]) -> HashSet<SharedString> {
        ids.iter()
            .map(|id| SharedString::from(id.to_string()))
            .collect()
    }

    #[test]
    fn folder_ids_cover_every_depth() {
        assert_eq!(folder_ids(&tree()), set(&["dir:users", "dir:users/admin"]));
    }

    #[test]
    fn collapsed_folders_that_are_gone_are_forgotten() {
        let mut collapsed = set(&["dir:users/admin", "dir:old"]);
        retain_present(&mut collapsed, &folder_ids(&tree()));
        assert_eq!(collapsed, set(&["dir:users/admin"]));
    }

    #[test]
    fn items_start_expanded_unless_collapsed() {
        let mut methods = HashMap::new();
        let mut counts = HashMap::new();
        let items = tree_items(
            &tree(),
            &set(&["dir:users/admin"]),
            &mut methods,
            &mut counts,
        );
        assert!(items[0].is_expanded(), "new folders start expanded");
        assert!(!items[0].children[0].is_expanded(), "a collapse is kept");
        assert_eq!(methods.len(), 3);
        assert_eq!(counts.get("dir:users").copied(), Some(2));
    }

    #[test]
    fn the_filter_keeps_matches_and_their_folders() {
        let kept = filter_nodes(&tree(), "ban");
        assert_eq!(count_requests(&kept), 1);
        assert_eq!(folder_ids(&kept), set(&["dir:users", "dir:users/admin"]));
        assert_eq!(count_requests(&filter_nodes(&tree(), "users")), 2);
        assert!(filter_nodes(&tree(), "nothing").is_empty());
        assert_eq!(count_requests(&filter_nodes(&tree(), "get")), 3);
    }
}
