//! Every content component of windlass-ui in one window, laid out like a
//! Windlass app: nav, page header, table, inspector (facts, code, diff).
//! Fake, generic data.
//!
//! ```sh
//! cargo run -p windlass-ui --example gallery
//! GALLERY_TAB=1 GALLERY_PAGE=error cargo run -p windlass-ui --example gallery
//! ```

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions,
    div, px, size,
};
use windlass_ui::{
    button::{danger_button, ghost_button, primary_button, secondary_button},
    caption::section_label,
    chip::{self, Tone},
    code::{CodeView, Language},
    empty::{EmptyState, ErrorState, LoadingState},
    inspector::{Facts, Inspector, Tabs},
    nav::{Nav, NavGroup, NavItem},
    page::PageHeader,
    table::{Cell, Column, Row, SortDir, TableEvent, TableState},
    theme::{self, TextScale as _},
    ui::{self, IconName, Input, InputEvent, InputState, Sizable as _},
};

/// One fake worker.
struct Worker {
    name: &'static str,
    tone: Tone,
    ready: &'static str,
    restarts: u32,
    age: &'static str,
    age_s: f64,
    image: &'static str,
    state: &'static str,
}

const WORKERS: &[Worker] = &[
    Worker {
        name: "web",
        tone: Tone::Success,
        ready: "2/2",
        restarts: 0,
        age: "33m",
        age_s: 1980.,
        image: "registry.local/web:1.8.2",
        state: "ready",
    },
    Worker {
        name: "postgres",
        tone: Tone::Success,
        ready: "1/1",
        restarts: 0,
        age: "33m",
        age_s: 1980.,
        image: "postgres:17-alpine",
        state: "ready",
    },
    Worker {
        name: "queue-consumer",
        tone: Tone::Accent,
        ready: "1/3",
        restarts: 2,
        age: "4m",
        age_s: 240.,
        image: "registry.local/consumer:0.9.0",
        state: "rolling out",
    },
    Worker {
        name: "report-builder",
        tone: Tone::Danger,
        ready: "0/1",
        restarts: 14,
        age: "2h",
        age_s: 7200.,
        image: "registry.local/reports:2.0.0-rc1",
        state: "failing",
    },
    Worker {
        name: "cache",
        tone: Tone::Neutral,
        ready: "0/0",
        restarts: 0,
        age: "6d",
        age_s: 518_400.,
        image: "redis:7",
        state: "scaled to zero",
    },
];

const CONFIG_YAML: &str = "# rendered from the saved definition
kind: Worker
metadata:
  name: web
  labels:
    app: web
    tier: \"frontend\"
spec:
  replicas: 2
  template:
    containers:
      - name: server
        image: registry.local/web:1.8.2
        env:
          - name: LOG_LEVEL
            value: info
";

const CONFIG_JSON: &str = r#"{
  "name": "web",
  "replicas": 2,
  "ready": true,
  "labels": { "app": "web", "tier": "frontend" },
  "ports": [8080, 9090]
}"#;

const QUERY_SQL: &str = "-- workers that restarted today
SELECT name, restarts, image
FROM workers
WHERE restarts > 0 AND state <> 'scaled to zero'
ORDER BY restarts DESC
LIMIT 50;";

const DIFF: &str = "--- live/worker/web
+++ applied/worker/web
@@ -6,5 +6,5 @@
 spec:
-  replicas: 2
+  replicas: 3
   template:
-      image: registry.local/web:1.8.2
+      image: registry.local/web:1.9.0
";

/// What the main area shows: the workers, or one of the table's states.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Workers,
    Empty,
    Loading,
    Error,
}

impl Page {
    fn id(self) -> &'static str {
        match self {
            Page::Workers => "workers",
            Page::Empty => "empty",
            Page::Loading => "loading",
            Page::Error => "error",
        }
    }
}

struct Gallery {
    page: Page,
    tab: usize,
    table: Entity<TableState>,
    filter: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

fn worker_rows() -> Vec<Row> {
    WORKERS
        .iter()
        .map(|w| Row {
            id: w.name.into(),
            cells: vec![
                Cell::new(w.name).dot(w.tone).strong(),
                Cell::new(w.ready),
                Cell::new(w.restarts.to_string()),
                Cell::new(w.age).sort_key(w.age_s),
                Cell::new(w.image),
            ],
        })
        .collect()
}

impl Gallery {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|cx| {
            let mut table = TableState::new(
                "workers",
                vec![
                    Column::new("Name").min_width(px(180.)),
                    Column::new("Ready").mono(),
                    Column::new("Restarts").numeric(),
                    Column::new("Age").numeric().muted(),
                    Column::new("Image")
                        .mono()
                        .muted()
                        .flex()
                        .min_width(px(200.)),
                ],
            )
            .sorted_by(3, SortDir::Desc)
            .empty_state(
                EmptyState::new("No workers in this space yet.")
                    .icon(IconName::Inbox)
                    .detail("Workers you create or import show up here.")
                    .action("Import a definition", |_, _| {}),
            );
            table.set_rows(worker_rows(), cx);
            table.select(Some("web".into()), cx);
            table
        });
        let filter = ui::text_input("Filter by name or image", "", window, cx);
        let subscriptions = vec![
            cx.subscribe(&table, |this, _, event: &TableEvent, cx| {
                let TableEvent::Select { .. } = event;
                this.tab = this.tab.min(4);
                cx.notify();
            }),
            cx.subscribe(&filter, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = input.read(cx).value().to_string();
                    this.table.update(cx, |t, cx| t.set_filter(query, cx));
                }
            }),
        ];
        let mut gallery = Self {
            page: Page::Workers,
            tab: std::env::var("GALLERY_TAB")
                .ok()
                .and_then(|t| t.parse().ok())
                .unwrap_or(0),
            table,
            filter,
            _subscriptions: subscriptions,
        };
        // `GALLERY_PAGE=empty|loading|error` opens on a table state.
        match std::env::var("GALLERY_PAGE").as_deref() {
            Ok("empty") => gallery.show(Page::Empty, cx),
            Ok("loading") => gallery.show(Page::Loading, cx),
            Ok("error") => gallery.show(Page::Error, cx),
            _ => {}
        }
        gallery
    }

    fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        let entity = cx.entity();
        self.table.update(cx, |t, cx| match page {
            Page::Workers => t.set_rows(worker_rows(), cx),
            Page::Empty => t.set_rows(Vec::new(), cx),
            Page::Loading => t.set_loading(LoadingState::new().caption("Fetching workers"), cx),
            Page::Error => t.set_error(
                ErrorState::new("connection refused: the daemon is not running").on_retry(
                    move |_, cx| {
                        entity.update(cx, |this, cx| this.show(Page::Workers, cx));
                    },
                ),
                cx,
            ),
        });
        cx.notify();
    }

    fn render_top_bar(&self) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::SPACE_12)
            .h(theme::TOP_BAR_H)
            .pl(px(88.))
            .pr(theme::SPACE_16)
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .child(
                div()
                    .flex()
                    .text_emphasis()
                    .font_weight(theme::WEIGHT_SEMIBOLD)
                    .child("gallery")
                    .child(div().text_color(theme::ACCENT).child(".")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_8)
                    .h(theme::CONTROL_H)
                    .px(theme::SPACE_10)
                    .rounded(theme::RADIUS)
                    .bg(theme::DANGER_SOFT_BG)
                    .border_1()
                    .border_color(theme::DANGER_SOFT_BORDER)
                    .child(div().text_mono().child("primary-site"))
                    .child(chip::prod_chip()),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_8)
                    .w(px(300.))
                    .h(theme::CONTROL_H)
                    .px(theme::SPACE_10)
                    .rounded(theme::RADIUS)
                    .bg(theme::SURFACE)
                    .border_1()
                    .border_color(theme::BORDER)
                    .text_color(theme::TEXT_3)
                    .child(div().flex_1().child("Search or run a command"))
                    .child(chip::kbd("⌘K")),
            )
    }

    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let item = |page: Page, label: &'static str, icon: IconName, count: &'static str| {
            NavItem::new(page.id(), label).icon(icon).count(count)
        };
        div()
            .w(px(232.))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(theme::HAIRLINE)
            .child(
                Nav::new("gallery-nav")
                    .group(
                        NavGroup::new("Objects")
                            .item(item(Page::Workers, "Workers", IconName::Cpu, "5"))
                            .item(
                                NavItem::new("queues", "Queues")
                                    .icon(IconName::Inbox)
                                    .count("3"),
                            )
                            .item(
                                NavItem::new("schedules", "Schedules")
                                    .icon(IconName::Calendar)
                                    .count("0"),
                            ),
                    )
                    .group(
                        NavGroup::new("Data")
                            .item(
                                NavItem::new("records", "Records")
                                    .icon(IconName::HardDrive)
                                    .count("12"),
                            )
                            .item(
                                NavItem::new("transfers", "Transfers")
                                    .icon(IconName::ArrowRight)
                                    .count("1")
                                    .attention(),
                            ),
                    )
                    .group(
                        NavGroup::new("Table states")
                            .collapsible()
                            .item(item(Page::Empty, "Empty", IconName::Inbox, ""))
                            .item(item(Page::Loading, "Loading", IconName::Loader, ""))
                            .item(item(Page::Error, "Error", IconName::CircleAlert, "")),
                    )
                    .group(
                        NavGroup::new("Tools")
                            .item(NavItem::new("import", "Import").icon(IconName::ArrowDown)),
                    )
                    .active(self.page.id())
                    .on_select(cx.listener(|this, id: &SharedString, _, cx| {
                        let page = match id.as_ref() {
                            "empty" => Page::Empty,
                            "loading" => Page::Loading,
                            "error" => Page::Error,
                            _ => Page::Workers,
                        };
                        this.show(page, cx);
                    })),
            )
    }

    fn render_main(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.table.read(cx).visible_rows().count();
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .child(
                PageHeader::new("Workers")
                    .subtitle(format!(
                        "primary-site / default · {count} objects · refreshed 3s ago"
                    ))
                    .child(div().w(px(220.)).child(Input::new(&self.filter).small()))
                    .child(primary_button("new-worker", "New worker")),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(theme::SPACE_24)
                    .child(self.table.clone()),
            )
    }

    fn render_inspector(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let table = self.table.read(cx);
        let selected = table
            .selected_id()
            .and_then(|id| WORKERS.iter().find(|w| w.name == id.as_ref()));
        let Some(worker) = selected else {
            return div()
                .size_full()
                .child(EmptyState::new("Select a worker to see its details."))
                .into_any_element();
        };
        let tabs = Tabs::new(
            "inspector-tabs",
            ["Overview", "YAML", "JSON", "SQL", "Diff"],
        )
        .selected(self.tab)
        .on_select(cx.listener(|this, ix: &usize, _, cx| {
            this.tab = *ix;
            cx.notify();
        }));
        let inspector = Inspector::new("inspector", "worker", worker.name)
            .state(chip::state_chip(worker.tone, worker.state))
            .action(secondary_button("scale", "Scale"))
            .action(secondary_button("restart", "Restart"))
            .action(secondary_button("logs", "Open logs"))
            .action(danger_button("delete", "Delete"))
            .tabs(tabs);
        match self.tab {
            0 => inspector
                .child(
                    Facts::new()
                        .fact("Space", "default")
                        .fact("Created", "2026-12-20 10:46 UTC")
                        .fact("Replicas", format!("{} ready", worker.ready))
                        .fact("Restarts", worker.restarts.to_string())
                        .fact("Image", worker.image)
                        .fact_element(
                            "Labels",
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(theme::SPACE_4)
                                .child(chip::tag("app=web"))
                                .child(chip::tag("tier=frontend")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(section_label("Instances").pb(theme::SPACE_8))
                        .children((0..2).map(|i| {
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::SPACE_10)
                                .h(px(32.))
                                .border_t_1()
                                .border_color(theme::HAIRLINE_SOFT)
                                .text_mono()
                                .child(chip::status_dot(worker.tone))
                                .child(
                                    div()
                                        .flex_1()
                                        .child(format!("{}-6bd469df5c-{i}x7", worker.name)),
                                )
                                .child(
                                    div()
                                        .text_color(theme::TEXT_2)
                                        .child("Running · 0 restarts"),
                                )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme::SPACE_8)
                        .child(section_label("Chips"))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(theme::SPACE_8)
                                .child(chip::prod_chip())
                                .child(chip::tag("v1.8.2"))
                                .child(chip::state_chip(Tone::Success, "healthy"))
                                .child(chip::state_chip(Tone::Accent, "pending"))
                                .child(chip::state_chip(Tone::Danger, "failed"))
                                .child(chip::state_chip(Tone::Neutral, "idle"))
                                .child(chip::count("12", false))
                                .child(chip::count("3", true))
                                .child(chip::kbd("⌘K"))
                                .child(ghost_button("details", "Details")),
                        ),
                )
                .into_any_element(),
            1 => inspector
                .flush()
                .child(
                    CodeView::new("code-yaml", CONFIG_YAML)
                        .language(Language::Yaml)
                        .line_numbers(true),
                )
                .into_any_element(),
            2 => inspector
                .flush()
                .child(CodeView::new("code-json", CONFIG_JSON).language(Language::Json))
                .into_any_element(),
            3 => inspector
                .flush()
                .child(CodeView::new("code-sql", QUERY_SQL).language(Language::Sql))
                .into_any_element(),
            _ => inspector
                .child(
                    div()
                        .text_color(theme::TEXT_2)
                        .child("Applying the edited definition changes two lines:"),
                )
                .child(CodeView::diff("code-diff", DIFF).framed().max_h(px(320.)))
                .into_any_element(),
        }
    }

    fn render_status_bar(&self) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::SPACE_16)
            .h(theme::STATUS_BAR_H)
            .px(theme::SPACE_16)
            .border_t_1()
            .border_color(theme::HAIRLINE)
            .text_caption()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_6)
                    .child(chip::dot(theme::ACCENT, px(6.)))
                    .child("daemon"),
            )
            .child("primary-site · default")
            .child(div().flex_1())
            .child("5 workers")
            .child("auto-refresh 5s")
    }
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = self.render_main(cx).into_any_element();
        let inspector = self.render_inspector(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::BG)
            .text_color(theme::TEXT)
            .font_family(theme::FONT_FAMILY)
            .text_body()
            .child(self.render_top_bar())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.render_nav(cx))
                    .child(div().flex_1().min_w_0().h_full().child(ui::inspector_split(
                        "gallery-split",
                        main,
                        inspector,
                        px(460.),
                    ))),
            )
            .child(self.render_status_bar())
    }
}

fn main() {
    gpui_platform::application()
        .with_assets(ui::assets())
        .run(|cx: &mut App| {
            ui::init(cx);
            let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("windlass-ui gallery".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                ..Default::default()
            };
            cx.open_window(options, |window, cx| {
                let view = cx.new(|cx| Gallery::new(window, cx));
                ui::root(view, window, cx)
            })
            .detach();
            cx.activate(true);
        });
}
