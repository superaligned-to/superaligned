use memory_core::js_json::JsonValue;

#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub desc: String,
    pub schema: JsonValue,
}

pub type Handler<D> = Box<dyn Fn(&mut D, &JsonValue) -> Result<String, String> + Send + Sync>;

pub struct Tool<D> {
    pub spec: ToolSpec,
    pub once: bool,
    pub handler: Handler<D>,
}

impl<D> Tool<D> {
    pub fn new<F>(spec: ToolSpec, once: bool, handler: F) -> Self
    where
        F: Fn(&mut D, &JsonValue) -> Result<String, String> + Send + Sync + 'static,
    {
        Self {
            spec,
            once,
            handler: Box::new(handler),
        }
    }
}

pub struct ToolSet<D> {
    tools: Vec<Tool<D>>,
}

impl<D> ToolSet<D> {
    #[must_use]
    pub fn new(tools: Vec<Tool<D>>) -> Self {
        Self { tools }
    }

    #[must_use]
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|t| t.spec.clone()).collect()
    }

    #[must_use]
    pub fn find(&self, name: &str) -> Option<&Tool<D>> {
        self.tools.iter().find(|t| t.spec.name == name)
    }
}
