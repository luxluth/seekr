use crate::plugin::{MessageToPlugins, Plugin, PluginUiEvent};
use crate::ui::plugin_widgets;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::Duration;

pub fn setup(
    rx_ui: async_channel::Receiver<PluginUiEvent>,
    to_plugins: Sender<MessageToPlugins>,
    plugins: Rc<RefCell<Vec<Plugin>>>,
    result_box: gtk::Box,
    scroll_container: gtk::ScrolledWindow,
    window: gtk::ApplicationWindow,
) {
    let plugins_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .name("pluginsBox")
        .css_name("pluginsBox")
        .build();

    glib::spawn_future_local(glib::clone!(
        #[strong]
        plugins_box,
        #[strong]
        scroll_container,
        #[strong]
        window,
        #[strong]
        to_plugins,
        #[strong]
        rx_ui,
        async move {
            let mut count = 0;
            let mut current_display_seq = 0;

            while let Ok(event) = rx_ui.recv().await {
                match event {
                    PluginUiEvent::NewSearch(seq) => {
                        current_display_seq = seq;
                        while let Some(c) = plugins_box.first_child() {
                            plugins_box.remove(&c);
                        }
                        if plugins_box.parent().is_some() {
                            result_box.remove(&plugins_box);
                        }
                        if result_box.first_child().is_none() {
                            scroll_container.set_visible(false);
                        }
                    }
                    PluginUiEvent::Processing {
                        plugin_name,
                        state,
                        seq,
                    } => {
                        if seq >= current_display_seq {
                            if state {
                                scroll_container.set_visible(true);
                                let spinner = gtk::Spinner::builder()
                                    .spinning(true)
                                    .vexpand(true)
                                    .valign(gtk::Align::Center)
                                    .halign(gtk::Align::Center)
                                    .build();
                                spinner.add_css_class(&plugin_name);
                                spinner.add_css_class("processing");
                                plugins_box.append(&spinner);
                                if plugins_box.parent().is_none() {
                                    result_box.append(&plugins_box);
                                }
                            } else {
                                let mut child = plugins_box.first_child();
                                let mut to_remove = Vec::new();
                                while let Some(c) = child {
                                    if c.has_css_class(&plugin_name)
                                        && c.has_css_class("processing")
                                    {
                                        to_remove.push(c.clone());
                                    }
                                    child = c.next_sibling();
                                }
                                for c in to_remove {
                                    plugins_box.remove(&c);
                                }
                            }
                        }
                    }
                    PluginUiEvent::ShowImageGrid {
                        plugin_name,
                        images,
                        subtitle,
                        seq,
                    } => {
                        if seq >= current_display_seq {
                            tracing::debug!(
                                "ShowImageGrid: {} images for {}",
                                images.len(),
                                plugin_name
                            );
                            scroll_container.set_visible(true);

                            let to_plugins_clone = to_plugins.clone();
                            let plugin_name_clone = plugin_name.clone();

                            let grid =
                                plugin_widgets::ImageGrid::new(images, subtitle, move |payload| {
                                    let _ = to_plugins_clone.send(MessageToPlugins::Activate {
                                        plugin_name: plugin_name_clone.clone(),
                                        payload,
                                    });
                                });

                            grid.widget.add_css_class(&plugin_name);

                            plugins_box.append(&grid.widget);
                            if plugins_box.parent().is_none() {
                                result_box.append(&plugins_box);
                            }
                        }
                    }
                    PluginUiEvent::ShowInfoBox {
                        plugin_name,
                        title,
                        body,
                        seq,
                    } => {
                        if seq >= current_display_seq {
                            scroll_container.set_visible(true);
                            let info = plugin_widgets::InfoBox::new(&title, &body);
                            info.widget.add_css_class(&plugin_name);
                            plugins_box.append(&info.widget);
                            if plugins_box.parent().is_none() {
                                result_box.append(&plugins_box);
                            }
                        }
                    }
                    PluginUiEvent::ShowConsole {
                        plugin_name,
                        command,
                        seq,
                    } => {
                        if seq >= current_display_seq {
                            scroll_container.set_visible(true);
                            let console = plugin_widgets::Console::new(&command);
                            console.widget.add_css_class(&plugin_name);
                            plugins_box.append(&console.widget);
                            if plugins_box.parent().is_none() {
                                result_box.append(&plugins_box);
                            }
                        }
                    }
                    PluginUiEvent::Clear { plugin_name, seq } => {
                        if seq >= current_display_seq {
                            tracing::debug!("Clearing results for plugin: {}", plugin_name);
                            let mut child = plugins_box.first_child();
                            let mut to_remove = Vec::new();
                            while let Some(c) = child {
                                if !c.has_css_class("processing")
                                    && c.has_css_class(&plugin_name)
                                {
                                    to_remove.push(c.clone());
                                }
                                child = c.next_sibling();
                            }
                            for c in to_remove {
                                plugins_box.remove(&c);
                            }
                        }
                    }
                    PluginUiEvent::PluginsReloaded(new_plugins) => {
                        *plugins.borrow_mut() = new_plugins;
                    }
                    PluginUiEvent::Close => {
                        window.close();
                    }
                }

                window.queue_resize();

                count += 1;
                // Yield to main loop every 5 items to keep UI responsive
                if count % 5 == 0 {
                    glib::timeout_future(Duration::from_millis(1)).await;
                }
            }
        }
    ));
}
