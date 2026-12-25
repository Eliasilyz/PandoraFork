use bridge::handle::BackendHandle;
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Icon, IndexPath, button::Button, h_flex, input::{Input, InputEvent, InputState}, select::{Select, SelectDelegate, SelectEvent, SelectItem, SelectState}, table::{DataTable, TableState}
};
use strum::IntoEnumIterator;

use crate::{
    component::{instance_list::{InstanceList, solid_green}, named_dropdown::{NamedDropdown, NamedDropdownItem}}, entity::{DataEntities, instance::InstanceEntries, metadata::FrontendMetadata}, icon::PandoraIcon, interface_config::{InstancesViewMode, InterfaceConfig}, pages::page::Page,
};

pub struct InstancesPage {
    instance_table: Entity<TableState<InstanceList>>,
    view_dropdown: Entity<SelectState<NamedDropdown<InstancesViewMode>>>,
    search_state: Entity<InputState>,

    metadata: Entity<FrontendMetadata>,
    instances: Entity<InstanceEntries>,

    backend_handle: BackendHandle,
}

impl InstancesPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let instance_table = InstanceList::create_table(data, window, cx);
        let view_dropdown = cx.new(|cx| {
            let items = InstancesViewMode::iter().map(|view| {
                NamedDropdownItem { name: view.name(), item: view }
            }).collect::<Vec<_>>();
            let current_view = InterfaceConfig::get(cx).instances_view_mode;
            let row = items.iter().position(|v| v.item == current_view).unwrap_or(0);
            let delegate = NamedDropdown::new(items);
            SelectState::new(delegate, Some(IndexPath::new(row)), window, cx)
        });
        cx.subscribe(&view_dropdown, |_, _, event: &SelectEvent<NamedDropdown<InstancesViewMode>>, cx| {
            let SelectEvent::Confirm(Some(view)) = event else {
                return;
            };
            InterfaceConfig::get_mut(cx).instances_view_mode = *view;
        }).detach();

        let search_state = cx.new(|cx| InputState::new(window, cx).placeholder(t::common::search()));
        cx.subscribe(&search_state, |this, state, event: &InputEvent, cx| {
            let InputEvent::Change = event else {
                return;
            };
            let query = state.read(cx).value();
            this.instance_table.update(cx, |table, cx| {
                table.delegate_mut().set_search(&query);
                cx.notify();
            });
            cx.notify();
        }).detach();

        Self {
            instance_table,
            view_dropdown,
            search_state,
            metadata: data.metadata.clone(),
            instances: data.instances.clone(),
            backend_handle: data.backend_handle.clone(),
        }
    }
}

impl Page for InstancesPage {
    fn controls(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let create_instance = Button::new("create_instance")
            .icon(PandoraIcon::Plus)
            .label(t::instance::create())
            .on_click(cx.listener(|this, _, window, cx| {
                crate::modals::create_instance::open_create_instance(this.metadata.clone(), this.instances.clone(),
                    this.backend_handle.clone(), window, cx);
            }));
        let create_instance = solid_green(create_instance, cx);

        // wrapping in div makes it not take up the full space of the titlebar
        let select_view = div()
            .child(Select::new(&self.view_dropdown).title_prefix(format!("{}: ", t::instance::view_mode())));

        let toggle_view = Button::new("toggle_view")
            .outline()
            .icon(PandoraIcon::Grid2x2)
            .on_click(cx.listener(|this, _, window, cx| {
                let view = match InterfaceConfig::get(cx).instances_view_mode {
                    InstancesViewMode::Cards => InstancesViewMode::List,
                    InstancesViewMode::List => InstancesViewMode::Cards,
                };
                InterfaceConfig::get_mut(cx).instances_view_mode = view;
                this.view_dropdown.update(cx, |dropdown, cx| {
                    dropdown.set_selected_value(&view, window, cx);
                });
                cx.notify();
            }));

        let instance_count = self.instances.read(cx).entries.values()
            .filter(|entry| entry.read(cx).name != schema::quickplay::INSTANCE_NAME)
            .count();

        // The negative margin pulls the badge next to the page title, past the title's right padding
        let count_badge = div()
            .ml(rems(-1.5))
            .px_2()
            .rounded_full()
            .bg(crate::theme_surfaces::card_badge_bg(cx))
            .text_sm()
            .child(instance_count.to_string());

        let search = div()
            .w_80()
            .min_w_32()
            .child(Input::new(&self.search_state)
                .prefix(Icon::new(PandoraIcon::Search).text_color(cx.theme().muted_foreground)));

        h_flex()
            .w_full()
            .gap_3()
            .child(count_badge)
            .child(div().flex_1())
            .child(search)
            .child(create_instance)
            .child(select_view)
            .child(toggle_view)
    }

    fn scrollable(&self, cx: &App) -> bool {
        match InterfaceConfig::get(cx).instances_view_mode {
            InstancesViewMode::Cards => true,
            InstancesViewMode::List => false,
        }
    }
}

impl Render for InstancesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match InterfaceConfig::get(cx).instances_view_mode {
            InstancesViewMode::Cards => {
                let cards = self.instance_table.update(cx, |table, cx| {
                    table.delegate().render_cards(cx)
                });
                div().size_full().p_4().child(cards).into_any_element()
            },
            InstancesViewMode::List => {
                DataTable::new(&self.instance_table).bordered(false).into_any_element()
            },
        }
    }
}

#[derive(Default)]
pub struct VersionList {
    pub versions: Vec<SharedString>,
    pub matched_versions: Vec<SharedString>,
}

impl SelectDelegate for VersionList {
    type Item = SharedString;

    fn items_count(&self, _section: usize) -> usize {
        self.matched_versions.len()
    }

    fn item(&self, ix: IndexPath) -> Option<&Self::Item> {
        self.matched_versions.get(ix.row)
    }

    fn position<V>(&self, value: &V) -> Option<IndexPath>
    where
        Self::Item: gpui_component::select::SelectItem<Value = V>,
        V: PartialEq,
    {
        for (ix, item) in self.matched_versions.iter().enumerate() {
            if item.value() == value {
                return Some(IndexPath::default().row(ix));
            }
        }

        None
    }

    fn perform_search(&mut self, query: &str, _window: &mut Window, _: &mut App) -> Task<()> {
        let lower_query = query.to_lowercase();

        self.matched_versions = self
            .versions
            .iter()
            .filter(|item| item.to_lowercase().starts_with(&lower_query))
            .cloned()
            .collect();

        Task::ready(())
    }
}