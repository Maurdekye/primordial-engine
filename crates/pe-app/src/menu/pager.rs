//! One window over a list of sections. Button IDs are assigned before slicing, so
//! turning a page cannot change what an existing button names.
use pe_render::menu::Button;
use pe_render::page_list::{PAGE_ROWS as ROWS, Row, Section};

#[derive(Default)]
pub(crate) struct Pager {
    index: usize,
    last: usize,
}

impl Pager {
    pub(crate) fn fraction(&self) -> Option<f64> {
        (self.last > 0).then(|| self.index as f64 / self.last as f64)
    }
    pub(crate) fn scroll(&mut self, at: f64) {
        self.index = (at.clamp(0., 1.) * self.last as f64).round() as usize;
    }
    pub(crate) fn window(&mut self, buttons: &mut Vec<Button>) {
        self.last = buttons.len().saturating_sub(ROWS);
        self.index = self.index.min(self.last);
        buttons.truncate(self.index + ROWS);
        buttons.drain(..self.index);
    }
    pub(crate) fn turn(&mut self, forward: bool) {
        self.index = if forward { (self.index + ROWS).min(self.last) } else { self.index.saturating_sub(ROWS) };
    }

    pub(crate) fn apply(&mut self, sections: &mut Vec<Section>, previous: u32, next: u32) -> bool {
        // Count an empty section's message as one row. Keep headings with their
        // first visible entry, including on a page starting midway through a list.
        let len = sections.iter().map(|s| s.rows.len().max(1)).sum::<usize>();
        self.last = if len <= ROWS { 0 } else { (len - 1) / ROWS * ROWS };
        self.index = self.index.min(self.last);
        if self.last == 0 {
            return false;
        }
        let start = self.index;
        let mut pos = 0;
        sections.retain_mut(|section| {
            let first = pos;
            pos += section.rows.len().max(1);
            if pos <= start || first >= start + ROWS {
                return false;
            }
            section.rows.truncate(start + ROWS - first);
            section.rows.drain(..start.saturating_sub(first));
            true
        });
        let control = Row {
            text: format!("{}-{} of {}", start + 1, (start + ROWS).min(len), len),
            buttons: vec![
                Button { id: previous, label: "Previous".into(), enabled: self.index > 0 },
                Button { id: next, label: "Next".into(), enabled: self.index < self.last },
            ],
            ..Default::default()
        };
        sections.insert(0, Section { rows: vec![control], ..Default::default() });
        true
    }
}
