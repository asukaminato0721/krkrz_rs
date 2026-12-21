//! Portable modal informational dialog for `System.inform`.
use crate::Services;
use anyhow::{Context, Result, ensure};
use krkrz_tjs::{Value, Vm};

/// A validated modal informational message with at least one button.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InformDialog {
    pub title: String,
    pub text: String,
    pub buttons: Vec<String>,
}

type Handler = Box<dyn FnMut(&InformDialog) -> Result<usize>>;

#[derive(Default)]
pub(crate) struct State {
    handler: Option<Handler>,
}

impl Services {
    pub fn set_inform_handler<F>(&mut self, handler: F)
    where
        F: FnMut(&InformDialog) -> Result<usize> + 'static,
    {
        self.inform.handler = Some(Box::new(handler));
    }

    pub(crate) fn system_inform(
        &mut self,
        vm: &mut Vm,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let text = args
            .first()
            .context("System.inform: missing argument 0")?
            .text();
        let title = match args.get(1) {
            Some(value) if *value != Value::Void => value.text(),
            _ => default_caption(vm, self, budget)?,
        };
        let custom_buttons = match args.get(2) {
            Some(value) if *value != Value::Void => Some(read_buttons(vm, self, value, budget)?),
            _ => None,
        };
        let has_custom_buttons = custom_buttons.is_some();
        let buttons = custom_buttons.unwrap_or_else(|| vec!["OK".into()]);
        self.messages.push(if title.is_empty() {
            text.clone()
        } else {
            format!("{title}: {text}")
        });
        let request = InformDialog {
            title,
            text,
            buttons,
        };
        let selected = match self.inform.handler.as_mut() {
            Some(handler) => {
                let index = handler(&request)?;
                ensure!(
                    index < request.buttons.len(),
                    "System.inform: button index out of range"
                );
                index
            }
            None => 0,
        };
        if has_custom_buttons {
            Ok(Value::Integer(selected as i64))
        } else {
            Ok(Value::Void)
        }
    }
}

fn default_caption(vm: &mut Vm, services: &mut Services, budget: &mut u64) -> Result<String> {
    match vm.global("System") {
        Some(system) => Ok(vm
            .get_property(
                &system,
                &Value::string("title"),
                true,
                false,
                services,
                budget,
            )?
            .text()),
        None => Ok(String::new()),
    }
}

fn read_buttons(
    vm: &mut Vm,
    services: &mut Services,
    array: &Value,
    budget: &mut u64,
) -> Result<Vec<String>> {
    let count = vm
        .get_property(
            array,
            &Value::string("count"),
            false,
            false,
            services,
            budget,
        )?
        .integer()?;
    ensure!(
        (1..=16).contains(&count),
        "System.inform: button count must be in 1..=16"
    );
    (0..count)
        .map(|i| {
            vm.get_property(array, &Value::Integer(i), false, false, services, budget)
                .map(|v| v.text())
        })
        .collect()
}
