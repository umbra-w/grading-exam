//! 只支持仓库静态夹具及 build_selector 产生的选择器子集。
use super::*;

struct Node {
    tag: String,
    attrs: BTreeMap<String, String>,
    parent: Option<ElRef>,
    children: Vec<ElRef>,
    text: String,
}
pub(super) struct MiniDom(Vec<Node>);

impl MiniDom {
    pub(super) fn parse(html: &str) -> Self {
        use quick_xml::{events::Event, Reader};
        // HTML 脚本内的 && 与小于号不是 XML 实体或标签。
        static SCRIPTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<script[^>]*>.*?</script>").unwrap());
        let markup = SCRIPTS.replace_all(html, "");
        let mut reader = Reader::from_str(&markup);
        reader.config_mut().check_end_names = false;
        let mut nodes: Vec<Node> = vec![];
        let mut stack: Vec<ElRef> = vec![];
        loop {
            match reader.read_event().unwrap() {
                Event::Eof => break,
                Event::Start(tag) | Event::Empty(tag) => {
                    let name = tag.name().as_ref().to_lowercase();
                    if name == "script" || name == "style" {
                        reader.read_to_end(tag.name()).unwrap();
                        continue;
                    }
                    let id = ElRef(nodes.len());
                    let attrs = tag
                        .html_attributes()
                        .map(|a| {
                            let a = a.unwrap();
                            (a.key.as_ref().to_string(), a.value.into_owned())
                        })
                        .collect();
                    let parent = stack.last().copied();
                    if let Some(p) = parent {
                        nodes[p.0].children.push(id);
                    }
                    if !matches!(name.as_str(), "input" | "meta" | "img" | "br" | "hr" | "link") {
                        stack.push(id);
                    }
                    nodes.push(Node { tag: name, attrs, parent, children: vec![], text: String::new() });
                }
                Event::End(_) => {
                    stack.pop();
                }
                Event::Text(t) => {
                    for el in &stack {
                        nodes[el.0].text.push_str(&t.html_content());
                    }
                }
                _ => {}
            }
        }
        Self(nodes)
    }
    pub(super) fn set_attr(&mut self, el: ElRef, name: &str, value: &str) {
        self.0[el.0].attrs.insert(name.into(), value.into());
    }
    fn simple(&self, id: ElRef, query: &str) -> Result<bool, SelectorError> {
        static PART: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"^([\w-]*)(?:#([\w-]+))?((?:\.[\w-]+)*)(?:\[([\w-]+)="([^"]*)"\])?(?::nth-of-type\((\d+)\))?$"#).unwrap()
        });
        let m = PART.captures(query).ok_or_else(|| SelectorError(query.into()))?;
        let node = &self.0[id.0];
        if !m[1].is_empty() && m[1] != node.tag {
            return Ok(false);
        }
        if m.get(2).is_some_and(|v| self.attr(id, "id").as_deref() != Some(v.as_str())) {
            return Ok(false);
        }
        if m[3].split('.').skip(1).any(|c| !self.class_list(id).iter().any(|s| s == c)) {
            return Ok(false);
        }
        if m.get(4).is_some() && self.attr(id, &m[4]).as_deref() != Some(&m[5]) {
            return Ok(false);
        }
        if let Some(n) = m.get(6) {
            let siblings = self.children(node.parent.unwrap());
            return Ok(
                siblings.iter().filter(|e| self.tag_name(**e) == node.tag).nth(n.as_str().parse::<usize>().unwrap() - 1) == Some(&id)
            );
        }
        Ok(true)
    }
}
impl PageDom for MiniDom {
    fn query_all(&self, query: &str) -> Result<Vec<ElRef>, SelectorError> {
        let mut result = vec![];
        for i in 0..self.0.len() {
            if self.matches(ElRef(i), query)? {
                result.push(ElRef(i))
            }
        }
        Ok(result)
    }
    fn matches(&self, el: ElRef, query: &str) -> Result<bool, SelectorError> {
        'group: for part in query.split(',') {
            let mut current = Some(el);
            for item in part.split('>').rev() {
                let Some(node) = current else { continue 'group };
                if !self.simple(node, item.trim())? {
                    continue 'group;
                }
                current = self.parent(node);
            }
            return Ok(true);
        }
        Ok(false)
    }
    fn tag_name(&self, el: ElRef) -> String {
        self.0[el.0].tag.clone()
    }
    fn attr(&self, el: ElRef, name: &str) -> Option<String> {
        self.0[el.0].attrs.get(name).cloned()
    }
    fn parent(&self, el: ElRef) -> Option<ElRef> {
        self.0[el.0].parent
    }
    fn children(&self, el: ElRef) -> Vec<ElRef> {
        self.0[el.0].children.clone()
    }
    fn text_content(&self, el: ElRef) -> String {
        self.0[el.0].text.clone()
    }
    fn element_by_id(&self, id: &str) -> Option<ElRef> {
        self.0.iter().position(|n| n.attrs.get("id").is_some_and(|s| s == id)).map(ElRef)
    }
    fn bounding_rect(&self, _: ElRef) -> BoundingRect {
        unreachable!("静态夹具无布局")
    }
    fn computed_style(&self, _: ElRef) -> ComputedStyle {
        unreachable!("静态夹具无样式计算")
    }
    fn input_value(&self, el: ElRef) -> String {
        self.attr(el, "value").unwrap_or_default()
    }
    fn is_disabled(&self, el: ElRef) -> bool {
        self.attr(el, "disabled").is_some()
    }
    fn title(&self) -> String {
        self.0.iter().find(|n| n.tag == "title").map(|n| n.text.clone()).unwrap_or_default()
    }
}
