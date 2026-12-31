//! What Studio's engines draw in the windows of Studio itself: most of its
//! panels, bars and dialogs. Studio shows these to no plugin.
use serde::{Deserialize, Serialize};

/// What one of Studio's widgets shows.
#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct DrawnPanel {
    /// The name of the widget.
    pub(crate) widget: String,
    pub(crate) size: [f64; 2],
    /// Each behind the one it is in.
    pub(crate) objects: Vec<DrawnObject>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct DrawnObject {
    /// The place plus one of the object it is in, and 0 right in the panel.
    pub(crate) up: usize,
    pub(crate) class: String,
    pub(crate) name: String,
    /// Left, top, width and height in the panel, and nothing for what is hidden
    /// or no part of a picture.
    pub(crate) at: Option<[f64; 4]>,
    pub(crate) clips: bool,
    pub(crate) text: String,
    /// What a box says while it is empty.
    pub(crate) hint: String,
    pub(crate) image: String,
}

#[cfg(not(target_os = "linux"))]
mod reading {
    use std::time::Duration;

    use anyhow::{Context, Result, ensure};

    use super::{DrawnObject, DrawnPanel};
    use crate::studio::native::field_batch::NativeField;
    use crate::studio::native::serializer::NativePropertyBatch;

    const LIMIT: Duration = Duration::from_secs(5);
    const MOST_OBJECTS: usize = 20_000;

    fn is_shown(class: &str) -> bool {
        crate::bytecode::inherits(class, "GuiObject")
    }

    /// An instance with its class and name, and the places of its children.
    struct Node<E> {
        entry: E,
        class: String,
        name: String,
        children: Vec<usize>,
    }

    /// The objects in a panel, which is the last of `entries` so far: it adds
    /// each behind the place of the one it is in. `below` gives the children of
    /// many instances, with their classes and names.
    pub(in super::super) fn walk<E: Copy>(
        entries: &mut Vec<(Option<usize>, E)>,
        below: impl Fn(&[E]) -> Result<Vec<Vec<(E, String, String)>>>,
    ) -> Result<Vec<DrawnObject>> {
        let panel = entries.len() - 1;
        let mut nodes = vec![Node {
            entry: entries[panel].1,
            class: String::new(),
            name: String::new(),
            children: Vec::new(),
        }];
        let mut level = 0..1;
        while !level.is_empty() {
            let parents: Vec<E> = nodes[level.clone()].iter().map(|node| node.entry).collect();
            for (parent, children) in level.clone().zip(below(&parents)?) {
                for (entry, class, name) in children {
                    let at = nodes.len();
                    nodes[parent].children.push(at);
                    nodes.push(Node {
                        entry,
                        class,
                        name,
                        children: Vec::new(),
                    });
                }
            }
            ensure!(
                nodes.len() < MOST_OBJECTS,
                "A panel of Studio is too large to read"
            );
            level = level.end..nodes.len();
        }
        let mut objects = Vec::<DrawnObject>::new();
        let mut next: Vec<_> = nodes[0].children.iter().rev().map(|at| (*at, 0)).collect();
        while let Some((at, up)) = next.pop() {
            let node = &mut nodes[at];
            if node.children.is_empty() && !is_shown(&node.class) {
                continue;
            }
            entries.push((Some(panel + up), node.entry));
            objects.push(DrawnObject {
                up,
                class: std::mem::take(&mut node.class),
                name: std::mem::take(&mut node.name),
                ..DrawnObject::default()
            });
            let up = objects.len();
            next.extend(node.children.iter().rev().map(|at| (*at, up)));
        }
        Ok(objects)
    }

    fn numbers<const N: usize>(text: &str) -> Option<[f64; N]> {
        let numbers = text.split(',').map(|number| number.trim().parse().ok());
        let numbers: Option<Vec<f64>> = numbers.collect();
        let numbers = numbers.filter(|numbers| numbers.iter().all(|number| number.is_finite()));
        numbers?.try_into().ok()
    }

    /// Reads all of `fields`, nothing where one has no value.
    fn read(
        batch: &mut NativePropertyBatch,
        fields: &[NativeField<'_>],
    ) -> Result<Vec<Option<String>>> {
        let mut values = Vec::with_capacity(fields.len());
        while values.len() < fields.len() {
            let answers = batch.run_fields(&fields[values.len()..], None, LIMIT)?;
            ensure!(!answers.is_empty(), "Studio read none of its panels");
            values.extend(answers.into_iter().map(|answer| Some(answer.ok()?.text)));
        }
        Ok(values)
    }

    /// Fills in what the objects of `panel` show, where the first target of
    /// `batch` is the panel, of this `class`, and the others are its objects.
    pub(in super::super) fn fill(
        batch: &mut NativePropertyBatch,
        first: usize,
        class: &str,
        panel: &mut DrawnPanel,
    ) -> Result<()> {
        let classes: Vec<String> = (panel.objects.iter())
            .map(|object| object.class.clone())
            .collect();
        let field = |target: usize, class, property| NativeField {
            target: first + target,
            class,
            property,
            text: None,
        };
        const PLACE: [&str; 4] = [
            "Visible",
            "AbsolutePosition",
            "AbsoluteSize",
            "ClipsDescendants",
        ];
        let mut fields = vec![field(0, class, "AbsoluteSize")];
        let shown: Vec<usize> = (0..classes.len())
            .filter(|at| is_shown(&classes[*at]))
            .collect();
        for at in &shown {
            fields.extend(PLACE.map(|property| field(at + 1, classes[*at].as_str(), property)));
        }
        let mut values = read(batch, &fields)?.into_iter();
        let size = values.next().flatten();
        panel.size = (size.as_deref().and_then(numbers))
            .with_context(|| format!("A panel of Studio has the size {size:?}"))?;
        for at in shown {
            let [visible, corner, size, clips] = std::array::from_fn(|_| values.next().flatten());
            let object = &mut panel.objects[at];
            object.clips = clips.as_deref() == Some("true");
            let place = corner
                .zip(size)
                .and_then(|(corner, size)| Some((numbers(&corner)?, numbers(&size)?)));
            object.at = place
                .filter(|_| visible.as_deref() == Some("true"))
                .map(|([left, top], [width, height])| [left, top, width, height]);
        }
        for at in 0..panel.objects.len() {
            let above = panel.objects[at].up;
            if above > 0 && is_shown(&classes[above - 1]) && panel.objects[above - 1].at.is_none() {
                panel.objects[at].at = None;
            }
        }
        let mut fields = Vec::new();
        for (at, object) in panel.objects.iter().enumerate() {
            let said: &[&str] = match object.class.as_str() {
                _ if object.at.is_none() => &[],
                "TextLabel" | "TextButton" => &["ContentText"],
                "TextBox" => &["Text", "PlaceholderText"],
                "ImageLabel" | "ImageButton" => &["Image"],
                _ => &[],
            };
            fields.extend(
                said.iter()
                    .map(|name| field(at + 1, classes[at].as_str(), name)),
            );
        }
        let values = read(batch, &fields)?;
        for (field, value) in fields.iter().zip(values) {
            let object: &mut DrawnObject = &mut panel.objects[field.target - first - 1];
            let value = value.unwrap_or_default();
            match field.property {
                "PlaceholderText" => object.hint = value,
                "Image" => object.image = value,
                _ => object.text = value,
            }
        }
        Ok(())
    }
}
#[cfg(not(target_os = "linux"))]
pub(super) use reading::{fill, walk};
