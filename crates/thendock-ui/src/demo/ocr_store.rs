use thendock_core::{CoreResult, DeleteFilter, VisualEvidence};

use crate::ocr::OcrIndexStore;

use super::{ops, store::MemoryContextStore};

impl OcrIndexStore for MemoryContextStore {
    fn list_ocr_evidence(&self) -> CoreResult<Vec<VisualEvidence>> {
        Ok(self.lock().visual_evidence.clone())
    }

    fn write_ocr_text(&self, evidence_id: &str, text: &str) -> CoreResult<bool> {
        let mut data = self.lock();
        let Some(evidence) = data
            .visual_evidence
            .iter_mut()
            .find(|item| item.id == evidence_id)
        else {
            return Ok(false);
        };
        evidence.ocr_text = Some(text.to_owned());
        Ok(true)
    }

    fn clear_all_ocr_text(&self) -> CoreResult<usize> {
        let mut cleared = 0;
        for evidence in &mut self.lock().visual_evidence {
            if evidence.ocr_text.take().is_some() {
                cleared += 1;
            }
        }
        Ok(cleared)
    }

    fn matching_ocr_ids(&self, filter: &DeleteFilter) -> CoreResult<Vec<String>> {
        Ok(ops::matching_ocr_ids(&self.lock(), filter))
    }
}
