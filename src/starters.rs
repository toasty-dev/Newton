//! Ready-made designs and components that ship inside the app.

use crate::document::{Document, NodeId, Problem, file, problem};

const KIT: &[u8] = include_bytes!("../assets/starters/kit.newton");
const KIT_PAGE: &str = "Components";

#[derive(Debug)]
pub struct Starter {
    pub name: &'static str,
    pub detail: &'static str,
    pub design: &'static [u8],
    pub preview: &'static [u8],
}

pub const STARTERS: [Starter; 3] = [
    Starter {
        name: "Mobile app",
        detail: "Three linked screens and a dialog",
        design: include_bytes!("../assets/starters/app.newton"),
        preview: include_bytes!("../assets/starters/app.png"),
    },
    Starter {
        name: "Dashboard",
        detail: "Sidebar, stats, chart and orders",
        design: include_bytes!("../assets/starters/dashboard.newton"),
        preview: include_bytes!("../assets/starters/dashboard.png"),
    },
    Starter {
        name: "Landing page",
        detail: "Navigation, hero and features",
        design: include_bytes!("../assets/starters/landing.newton"),
        preview: include_bytes!("../assets/starters/landing.png"),
    },
];

/// Copies the starter components and their styles onto a page of their own.
pub fn add_kit(document: &mut Document) -> Result<NodeId, Problem> {
    let kit = file::from_bytes(KIT)?;
    let source = kit.get(kit.pages[0])?;
    let there = document
        .pages
        .iter()
        .filter_map(|page| document.node(*page));
    if there.filter(|page| page.name == KIT_PAGE).any(|page| {
        let first = page.children.iter().filter_map(|id| document.node(*id));
        first.into_iter().any(|node| node.name == "Button")
    }) {
        return problem("the starter kit is already on the Components page");
    }
    let page = document.add_page(KIT_PAGE);
    document.update(page, |node| node.fills.clone_from(&source.fills))?;
    document.paste(&kit.copy(&source.children), page, None, (0.0, 0.0))?;
    Ok(page)
}
