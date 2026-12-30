//! Host context construction, JSX `createElement` runtime, and semantic control/viewer extraction.
use super::Vm;
use crate::{
    error::{CallbackId, ScriptError, SourceSpan},
    types::{ControlAction, ControlDescriptor, HostBridge, PanelOutput, ViewerBlock, ViewerOutput},
    value::{ElemId, JsElement, JsObject, NativeFn, ObjId, UiKind, Value},
};

const MAX_UI_DEPTH: usize = 32;

impl Vm {
    pub(super) fn build_ui_object(
        &mut self,
        include_host_handles: bool,
    ) -> Result<ObjId, ScriptError> {
        let mut ui = JsObject::new();
        ui.set(
            "Button".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Button)),
            None,
        )?;
        ui.set(
            "Text".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Text)),
            None,
        )?;
        ui.set(
            "Section".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Section)),
            None,
        )?;
        ui.set(
            "Row".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Row)),
            None,
        )?;
        ui.set(
            "Column".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Column)),
            None,
        )?;
        ui.set(
            "List".into(),
            Value::Native(NativeFn::UiComponent(UiKind::List)),
            None,
        )?;
        ui.set(
            "Fragment".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Fragment)),
            None,
        )?;
        ui.set(
            "Toggle".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Toggle)),
            None,
        )?;
        ui.set(
            "button".into(),
            Value::Native(NativeFn::UiButtonHelper),
            None,
        )?;
        ui.set("text".into(), Value::Native(NativeFn::UiTextHelper), None)?;
        ui.set("list".into(), Value::Native(NativeFn::UiListHelper), None)?;
        ui.set(
            "section".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Section)),
            None,
        )?;
        ui.set(
            "row".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Row)),
            None,
        )?;
        ui.set(
            "column".into(),
            Value::Native(NativeFn::UiComponent(UiKind::Column)),
            None,
        )?;
        ui.set("toast".into(), Value::Native(NativeFn::UiToast), None)?;

        if include_host_handles {
            let commands = self.build_commands_object()?;
            let state = self.build_state_object()?;
            ui.set("commands".into(), Value::Object(commands), None)?;
            ui.set("state".into(), Value::Object(state), None)?;
        }
        self.heap.alloc_object(ui)
    }

    fn build_commands_object(&mut self) -> Result<ObjId, ScriptError> {
        let mut commands = JsObject::new();
        commands.set("run".into(), Value::Native(NativeFn::CommandsRun), None)?;
        self.heap.alloc_object(commands)
    }

    fn build_state_object(&mut self) -> Result<ObjId, ScriptError> {
        let mut media = JsObject::new();
        media.set("get".into(), Value::Native(NativeFn::MediaGet), None)?;
        media.set("set".into(), Value::Native(NativeFn::MediaSet), None)?;
        media.set("update".into(), Value::Native(NativeFn::MediaUpdate), None)?;
        let media_id = self.heap.alloc_object(media)?;

        let mut state = JsObject::new();
        state.set("media".into(), Value::Object(media_id), None)?;
        self.heap.alloc_object(state)
    }

    pub(super) fn build_context_object(&mut self) -> Result<Value, ScriptError> {
        let commands = self.build_commands_object()?;
        let state = self.build_state_object()?;
        let ui = self.build_ui_object(false)?;

        let mut ctx = JsObject::new();
        ctx.set("commands".into(), Value::Object(commands), None)?;
        ctx.set("state".into(), Value::Object(state), None)?;
        ctx.set("ui".into(), Value::Object(ui), None)?;
        Ok(Value::Object(self.heap.alloc_object(ctx)?))
    }

    pub(super) fn build_view_object(&mut self) -> Result<Value, ScriptError> {
        let mut resource = JsObject::new();
        resource.set(
            "readText".into(),
            Value::Native(NativeFn::ResourceReadText),
            None,
        )?;
        let resource_id = self.heap.alloc_object(resource)?;

        let commands = self.build_commands_object()?;
        let state = self.build_state_object()?;
        let ui = self.build_ui_object(false)?;

        let mut view = JsObject::new();
        view.set("resource".into(), Value::Object(resource_id), None)?;
        view.set("ui".into(), Value::Object(ui), None)?;
        view.set("commands".into(), Value::Object(commands), None)?;
        view.set("state".into(), Value::Object(state), None)?;
        Ok(Value::Object(self.heap.alloc_object(view)?))
    }

    pub(super) fn native_create_element(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let Some(tag) = args.first() else {
            return Err(ScriptError::InvalidControl {
                reason: "createElement requires a component type".into(),
            });
        };
        let props_arg = args.get(1).cloned().unwrap_or(Value::Null);
        let raw_children = if args.len() > 2 { &args[2..] } else { &[] };
        let mut flat_children = Vec::new();
        let mut visited = 0usize;
        self.flatten_children(raw_children, &mut flat_children, 0, &mut visited, host)?;

        // User-defined function component
        if let Value::Closure(cid) = tag {
            let mut props_obj = JsObject::new();
            if let Value::Object(pid) = props_arg {
                let entries: Vec<(String, Value)> = self
                    .heap
                    .obj(pid)
                    .iter()
                    .map(|(k, v)| (k.to_owned(), v.clone()))
                    .collect();
                for (k, v) in entries {
                    props_obj.set(k, v, span)?;
                }
            }
            if !flat_children.is_empty() {
                let arr = self.heap.alloc_array(flat_children)?;
                props_obj.set("children".into(), Value::Array(arr), span)?;
            }
            let merged_id = self.heap.alloc_object(props_obj)?;
            return self.call_closure(
                *cid,
                Value::Undefined,
                &[Value::Object(merged_id)],
                span,
                host,
            );
        }

        let kind = match tag {
            Value::Native(NativeFn::UiComponent(k)) => *k,
            Value::String(name) => {
                UiKind::from_tag(name).ok_or_else(|| ScriptError::InvalidControl {
                    reason: format!("unsupported UI element `{name}`"),
                })?
            }
            _ => {
                return Err(ScriptError::InvalidControl {
                    reason: "unsupported createElement component".into(),
                });
            }
        };

        let props_id = match props_arg {
            Value::Null | Value::Undefined => self.heap.alloc_object(JsObject::new())?,
            Value::Object(oid) => oid,
            _ => {
                return Err(ScriptError::InvalidControl {
                    reason: "element props must be an object or null".into(),
                });
            }
        };

        if let Some(prop_children) = self.heap.obj(props_id).get("children").cloned()
            && flat_children.is_empty()
        {
            self.flatten_children(&[prop_children], &mut flat_children, 0, &mut visited, host)?;
        }

        let elem = JsElement {
            kind,
            props: props_id,
            children: flat_children,
        };
        Ok(Value::Element(self.heap.alloc_element(elem)?))
    }

    pub(super) fn native_ui_component(
        &mut self,
        kind: UiKind,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let mut call_args = Vec::with_capacity(args.len() + 1);
        call_args.push(Value::Native(NativeFn::UiComponent(kind)));
        call_args.extend_from_slice(args);
        self.native_create_element(&call_args, span, host)
    }

    pub(super) fn native_ui_text_helper(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let text = match args.first() {
            Some(Value::Object(oid)) => {
                let elem = JsElement {
                    kind: UiKind::Text,
                    props: *oid,
                    children: Vec::new(),
                };
                return Ok(Value::Element(self.heap.alloc_element(elem)?));
            }
            Some(v) => self.value_to_string(v, host)?,
            None => String::new(),
        };
        let s = self.heap.alloc_string(text)?;
        let mut props = JsObject::new();
        props.set("text".into(), Value::String(s), span)?;
        let props_id = self.heap.alloc_object(props)?;
        let elem = JsElement {
            kind: UiKind::Text,
            props: props_id,
            children: Vec::new(),
        };
        Ok(Value::Element(self.heap.alloc_element(elem)?))
    }

    pub(super) fn native_ui_button_helper(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        self.native_ui_component(UiKind::Button, args, span, host)
    }

    pub(super) fn native_ui_list_helper(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let items = match args.first() {
            Some(Value::Array(aid)) => self.heap.arr(*aid).to_vec(),
            Some(Value::Object(oid)) => {
                let elem = JsElement {
                    kind: UiKind::List,
                    props: *oid,
                    children: Vec::new(),
                };
                return Ok(Value::Element(self.heap.alloc_element(elem)?));
            }
            _ => {
                return Err(ScriptError::InvalidOutput {
                    reason: "ui.list expects an array of items".into(),
                });
            }
        };
        let mapper = args.get(1).cloned();
        let mut children = Vec::with_capacity(items.len());
        for (idx, item) in items.into_iter().enumerate() {
            self.step(host)?;
            let rendered = if let Some(ref func) = mapper {
                if !func.is_callable() {
                    return Err(ScriptError::InvalidOutput {
                        reason: "ui.list mapper must be a function".into(),
                    });
                }
                self.call_value(
                    func.clone(),
                    Value::Undefined,
                    &[item, Value::Number(idx as f64)],
                    span,
                    host,
                )?
            } else {
                item
            };
            children.push(rendered);
        }
        let props_id = self.heap.alloc_object(JsObject::new())?;
        let elem = JsElement {
            kind: UiKind::List,
            props: props_id,
            children,
        };
        Ok(Value::Element(self.heap.alloc_element(elem)?))
    }

    fn max_ui_visited_nodes(&self) -> usize {
        self.limits.max_collection_len.saturating_mul(4).max(256)
    }

    fn charge_ui_node(
        &mut self,
        visited: &mut usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.step(host)?;
        *visited = visited.saturating_add(1);
        if *visited > self.max_ui_visited_nodes() {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        Ok(())
    }

    fn flatten_children(
        &mut self,
        items: &[Value],
        out: &mut Vec<Value>,
        depth: usize,
        visited: &mut usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.charge_ui_node(visited, host)?;
        if depth > MAX_UI_DEPTH {
            return Err(ScriptError::InvalidControl {
                reason: "UI element tree exceeds maximum nesting depth".into(),
            });
        }
        for item in items {
            self.charge_ui_node(visited, host)?;
            match item {
                Value::Undefined | Value::Null | Value::Bool(_) => {}
                Value::Array(aid) => {
                    let nested = self.heap.arr(*aid).to_vec();
                    self.flatten_children(&nested, out, depth + 1, visited, host)?;
                }
                other => {
                    if out.len() >= self.limits.max_collection_len {
                        return Err(ScriptError::CollectionLimitExceeded {
                            limit: self.limits.max_collection_len,
                        });
                    }
                    out.push(other.clone());
                }
            }
        }
        Ok(())
    }

    pub(super) fn extract_panel_output(
        &mut self,
        value: &Value,
        host: &mut dyn HostBridge,
    ) -> Result<PanelOutput, ScriptError> {
        let mut output = PanelOutput::default();
        let mut text_auto_idx = 0usize;
        let mut visited = 0usize;
        match value {
            Value::Element(eid) => {
                self.collect_panel_element(
                    *eid,
                    &mut output,
                    &mut text_auto_idx,
                    0,
                    &mut visited,
                    host,
                )?;
            }
            Value::Array(aid) => {
                let items = self.heap.arr(*aid).to_vec();
                for item in &items {
                    self.collect_panel_value(
                        item,
                        &mut output,
                        &mut text_auto_idx,
                        0,
                        &mut visited,
                        host,
                    )?;
                }
            }
            Value::Object(oid) => {
                let title = self.heap.obj(*oid).get("title").cloned();
                if let Some(Value::String(t)) = title {
                    output.title = Some(t.to_string());
                }
                if let Some(Value::Array(layout_id)) = self.heap.obj(*oid).get("layout").cloned() {
                    let items = self.heap.arr(layout_id).to_vec();
                    for item in items {
                        self.step(host)?;
                        let Value::String(slot) = item else {
                            return Err(ScriptError::InvalidControl {
                                reason: "panel layout entries must be strings".into(),
                            });
                        };
                        output.layout.push(slot.to_string());
                    }
                }
                let mut found_any = false;
                if let Some(btn) = self.heap.obj(*oid).get("button").cloned() {
                    found_any = true;
                    self.collect_panel_value(
                        &btn,
                        &mut output,
                        &mut text_auto_idx,
                        0,
                        &mut visited,
                        host,
                    )?;
                }
                if let Some(controls) = self.heap.obj(*oid).get("controls").cloned() {
                    found_any = true;
                    self.collect_panel_value(
                        &controls,
                        &mut output,
                        &mut text_auto_idx,
                        0,
                        &mut visited,
                        host,
                    )?;
                }
                if let Some(children) = self.heap.obj(*oid).get("children").cloned() {
                    found_any = true;
                    self.collect_panel_value(
                        &children,
                        &mut output,
                        &mut text_auto_idx,
                        0,
                        &mut visited,
                        host,
                    )?;
                }
                if !found_any && self.heap.obj(*oid).contains_key("id") {
                    let desc =
                        self.extract_descriptor_from_object(*oid, None, &mut text_auto_idx)?;
                    output.controls.push(desc);
                }
            }
            _ => {
                return Err(ScriptError::InvalidOutput {
                    reason: "panel() must return a UI element, control array, or panel descriptor object".into(),
                });
            }
        }
        Ok(output)
    }

    fn collect_panel_value(
        &mut self,
        value: &Value,
        output: &mut PanelOutput,
        text_auto_idx: &mut usize,
        depth: usize,
        visited: &mut usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.charge_ui_node(visited, host)?;
        if depth > MAX_UI_DEPTH {
            return Err(ScriptError::InvalidControl {
                reason: "UI element tree exceeds maximum nesting depth".into(),
            });
        }
        match value {
            Value::Undefined | Value::Null | Value::Bool(_) => Ok(()),
            Value::Element(eid) => {
                self.collect_panel_element(*eid, output, text_auto_idx, depth, visited, host)
            }
            Value::Array(aid) => {
                let items = self.heap.arr(*aid).to_vec();
                for item in &items {
                    self.collect_panel_value(
                        item,
                        output,
                        text_auto_idx,
                        depth + 1,
                        visited,
                        host,
                    )?;
                }
                Ok(())
            }
            Value::Object(oid) => {
                if output.controls.len() >= self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
                let desc = self.extract_descriptor_from_object(*oid, None, text_auto_idx)?;
                output.controls.push(desc);
                Ok(())
            }
            _ => Err(ScriptError::InvalidControl {
                reason: "unexpected non-control value in panel output".into(),
            }),
        }
    }

    fn collect_panel_element(
        &mut self,
        eid: ElemId,
        output: &mut PanelOutput,
        text_auto_idx: &mut usize,
        depth: usize,
        visited: &mut usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.charge_ui_node(visited, host)?;
        if depth > MAX_UI_DEPTH {
            return Err(ScriptError::InvalidControl {
                reason: "UI element tree exceeds maximum nesting depth".into(),
            });
        }
        let elem = self.heap.element(eid).clone();
        match elem.kind {
            UiKind::Fragment | UiKind::Row | UiKind::Column | UiKind::Section | UiKind::List => {
                if elem.kind == UiKind::Section
                    && output.title.is_none()
                    && let Some(Value::String(title)) = self.heap.obj(elem.props).get("title")
                {
                    output.title = Some(title.to_string());
                }
                for child in &elem.children {
                    self.collect_panel_value(
                        child,
                        output,
                        text_auto_idx,
                        depth + 1,
                        visited,
                        host,
                    )?;
                }
                Ok(())
            }
            UiKind::Button | UiKind::Toggle => {
                if output.controls.len() >= self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
                let child_text = self.collect_inline_text(&elem.children, host)?;
                let desc = self.extract_descriptor_from_object(
                    elem.props,
                    Some((elem.kind, child_text)),
                    text_auto_idx,
                )?;
                output.controls.push(desc);
                Ok(())
            }
            UiKind::Text => {
                if output.controls.len() >= self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
                let child_text = self.collect_inline_text(&elem.children, host)?;
                let desc = self.extract_descriptor_from_object(
                    elem.props,
                    Some((UiKind::Text, child_text)),
                    text_auto_idx,
                )?;
                output.controls.push(desc);
                Ok(())
            }
        }
    }

    fn collect_inline_text(
        &mut self,
        children: &[Value],
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        let mut buf = String::new();
        for child in children {
            self.step(host)?;
            match child {
                Value::String(s) => buf.push_str(s),
                Value::Number(_) => {
                    buf.push_str(&self.value_to_string(child, host)?);
                }
                _ => {}
            }
            if buf.len() > self.limits.max_string_bytes {
                return Err(ScriptError::StringLimitExceeded {
                    limit: self.limits.max_string_bytes,
                });
            }
        }
        Ok(buf)
    }

    fn extract_descriptor_from_object(
        &mut self,
        oid: ObjId,
        element_hint: Option<(UiKind, String)>,
        text_auto_idx: &mut usize,
    ) -> Result<ControlDescriptor, ScriptError> {
        let obj = self.heap.obj(oid).clone();
        let role = match (element_hint.as_ref(), obj.get("role")) {
            (_, Some(Value::String(r))) => r.to_string(),
            (Some((kind, _)), _) => kind.role().to_owned(),
            (None, _) => "button".to_owned(),
        };
        let is_text = role == "text";

        let id = match obj.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.to_string(),
            None if is_text => {
                let idx = *text_auto_idx;
                *text_auto_idx += 1;
                format!("text-{idx}")
            }
            _ => {
                return Err(ScriptError::InvalidControl {
                    reason: format!("{role} control requires a non-empty string `id`"),
                });
            }
        };

        let child_text = element_hint
            .as_ref()
            .map(|(_, t)| t.as_str())
            .unwrap_or_default();

        let label = match obj.get("label") {
            Some(Value::String(s)) => s.to_string(),
            Some(_) => {
                return Err(ScriptError::InvalidControl {
                    reason: format!("control `{id}` label must be a string"),
                });
            }
            None => match obj.get("text") {
                Some(Value::String(s)) => s.to_string(),
                None if !child_text.is_empty() => child_text.to_owned(),
                _ => String::new(),
            },
        };

        if !is_text && label.trim().is_empty() {
            return Err(ScriptError::InvalidControl {
                reason: format!("control `{id}` missing accessible label"),
            });
        }

        let value = match obj.get("value") {
            Some(Value::String(s)) => Some(s.to_string()),
            Some(Value::Number(n)) => Some(crate::value::format_js_number(*n)),
            Some(Value::Bool(b)) => Some(b.to_string()),
            Some(Value::Undefined | Value::Null) | None => {
                if is_text {
                    match obj.get("text") {
                        Some(Value::String(s)) => Some(s.to_string()),
                        _ if !child_text.is_empty() => Some(child_text.to_owned()),
                        _ => None,
                    }
                } else {
                    None
                }
            }
            _ => {
                return Err(ScriptError::InvalidControl {
                    reason: format!("control `{id}` value must be a primitive"),
                });
            }
        };

        let description = match obj.get("description") {
            Some(Value::String(s)) => Some(s.to_string()),
            Some(Value::Undefined | Value::Null) | None => None,
            _ => {
                return Err(ScriptError::InvalidControl {
                    reason: format!("control `{id}` description must be a string"),
                });
            }
        };

        let disabled = match obj.get("disabled") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Undefined | Value::Null) | None => false,
            _ => {
                return Err(ScriptError::InvalidControl {
                    reason: format!("control `{id}` disabled must be a boolean"),
                });
            }
        };

        let cmd_prop = obj.get("command").filter(|v| !v.is_nullish());
        let cb_prop = obj
            .get("onClick")
            .or_else(|| obj.get("onPress"))
            .or_else(|| obj.get("onAction"))
            .or_else(|| obj.get("onChange"))
            .filter(|v| !v.is_nullish());

        if cmd_prop.is_some() && cb_prop.is_some() {
            return Err(ScriptError::InvalidControl {
                reason: format!(
                    "control `{id}` cannot specify both `command` and callback handler"
                ),
            });
        }

        let action = if let Some(cb) = cb_prop {
            let Value::Closure(cid) = cb else {
                return Err(ScriptError::InvalidControl {
                    reason: format!("control `{id}` event handler must be a function"),
                });
            };
            let handle = self.register_callback(*cid)?;
            ControlAction::Callback(handle)
        } else if let Some(cmd) = cmd_prop {
            let Value::String(cmd_id) = cmd else {
                return Err(ScriptError::InvalidControl {
                    reason: format!("control `{id}` command must be a string"),
                });
            };
            if cmd_id.trim().is_empty() {
                return Err(ScriptError::InvalidControl {
                    reason: format!("control `{id}` command cannot be empty"),
                });
            }
            ControlAction::Command(cmd_id.to_string())
        } else {
            ControlAction::None
        };

        Ok(ControlDescriptor {
            id,
            label,
            role,
            action,
            value,
            description,
            disabled,
        })
    }

    fn register_callback(
        &mut self,
        closure: crate::value::ClosureId,
    ) -> Result<CallbackId, ScriptError> {
        if self.callbacks.len() >= self.limits.max_callbacks {
            return Err(ScriptError::CallbackLimitExceeded {
                limit: self.limits.max_callbacks,
            });
        }
        let id = CallbackId(self.next_callback_id);
        self.next_callback_id = self.next_callback_id.saturating_add(1);
        self.callbacks.insert(id, closure);
        Ok(id)
    }

    pub(super) fn extract_viewer_output(
        &mut self,
        value: &Value,
        host: &mut dyn HostBridge,
    ) -> Result<ViewerOutput, ScriptError> {
        let mut output = ViewerOutput::default();
        let mut text_auto_idx = 0usize;
        let mut visited = 0usize;
        self.collect_viewer_value(
            value,
            &mut output,
            &mut text_auto_idx,
            0,
            &mut visited,
            host,
        )?;
        Ok(output)
    }

    fn collect_viewer_value(
        &mut self,
        value: &Value,
        output: &mut ViewerOutput,
        text_auto_idx: &mut usize,
        depth: usize,
        visited: &mut usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.charge_ui_node(visited, host)?;
        if depth > MAX_UI_DEPTH {
            return Err(ScriptError::InvalidOutput {
                reason: "viewer output nesting depth exceeded".into(),
            });
        }
        match value {
            Value::Undefined | Value::Null => Ok(()),
            Value::String(s) => {
                if output.blocks.len() >= self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
                output.blocks.push(ViewerBlock {
                    kind: "text".into(),
                    text: s.to_string(),
                });
                Ok(())
            }
            Value::Element(eid) => {
                let elem = self.heap.element(*eid).clone();
                match elem.kind {
                    UiKind::Text => {
                        let text = match self.heap.obj(elem.props).get("text") {
                            Some(Value::String(s)) => s.to_string(),
                            _ => match self.heap.obj(elem.props).get("label") {
                                Some(Value::String(s)) => s.to_string(),
                                _ => self.collect_inline_text(&elem.children, host)?,
                            },
                        };
                        if output.blocks.len() >= self.limits.max_collection_len {
                            return Err(ScriptError::CollectionLimitExceeded {
                                limit: self.limits.max_collection_len,
                            });
                        }
                        output.blocks.push(ViewerBlock {
                            kind: "text".into(),
                            text,
                        });
                        Ok(())
                    }
                    UiKind::Button | UiKind::Toggle => {
                        let child_text = self.collect_inline_text(&elem.children, host)?;
                        let desc = self.extract_descriptor_from_object(
                            elem.props,
                            Some((elem.kind, child_text)),
                            text_auto_idx,
                        )?;
                        output.controls.push(desc);
                        Ok(())
                    }
                    UiKind::Fragment
                    | UiKind::List
                    | UiKind::Row
                    | UiKind::Column
                    | UiKind::Section => {
                        if elem.kind == UiKind::Section
                            && output.title.is_none()
                            && let Some(Value::String(title)) =
                                self.heap.obj(elem.props).get("title")
                        {
                            output.title = Some(title.to_string());
                        }
                        for child in &elem.children {
                            self.collect_viewer_value(
                                child,
                                output,
                                text_auto_idx,
                                depth + 1,
                                visited,
                                host,
                            )?;
                        }
                        Ok(())
                    }
                }
            }
            Value::Array(aid) => {
                let items = self.heap.arr(*aid).to_vec();
                for item in &items {
                    self.collect_viewer_value(
                        item,
                        output,
                        text_auto_idx,
                        depth + 1,
                        visited,
                        host,
                    )?;
                }
                Ok(())
            }
            Value::Object(oid) => {
                let obj = self.heap.obj(*oid).clone();
                if let Some(Value::String(title)) = obj.get("title") {
                    output.title = Some(title.to_string());
                }
                if let Some(Value::String(body)) = obj.get("body") {
                    output.blocks.push(ViewerBlock {
                        kind: "text".into(),
                        text: body.to_string(),
                    });
                }
                if let Some(blocks) = obj.get("blocks") {
                    match blocks {
                        Value::Array(aid) => {
                            let items = self.heap.arr(*aid).to_vec();
                            for item in &items {
                                self.charge_ui_node(visited, host)?;
                                match item {
                                    Value::Object(boid) => {
                                        let bobj = self.heap.obj(*boid);
                                        let kind = bobj
                                            .get("kind")
                                            .and_then(|v| match v {
                                                Value::String(s) => Some(s.to_string()),
                                                _ => None,
                                            })
                                            .unwrap_or_else(|| "text".into());
                                        let text = bobj
                                            .get("text")
                                            .and_then(|v| match v {
                                                Value::String(s) => Some(s.to_string()),
                                                _ => None,
                                            })
                                            .ok_or_else(|| ScriptError::InvalidOutput {
                                                reason:
                                                    "viewer block object requires string `text`"
                                                        .into(),
                                            })?;
                                        output.blocks.push(ViewerBlock { kind, text });
                                    }
                                    other => self.collect_viewer_value(
                                        other,
                                        output,
                                        text_auto_idx,
                                        depth + 1,
                                        visited,
                                        host,
                                    )?,
                                }
                            }
                        }
                        other => {
                            self.collect_viewer_value(
                                other,
                                output,
                                text_auto_idx,
                                depth + 1,
                                visited,
                                host,
                            )?;
                        }
                    }
                }
                if let Some(controls) = obj.get("controls") {
                    let mut panel_tmp = PanelOutput::default();
                    self.collect_panel_value(
                        controls,
                        &mut panel_tmp,
                        text_auto_idx,
                        depth + 1,
                        visited,
                        host,
                    )?;
                    output.controls.extend(panel_tmp.controls);
                }
                Ok(())
            }
            _ => Err(ScriptError::InvalidOutput {
                reason: "open() must return a UI element, text, array, or viewer object".into(),
            }),
        }
    }
}
