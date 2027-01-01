use std::{cell::RefCell, path::PathBuf};

use anyhow::Result;
use futures::channel::oneshot;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::ProtocolObject,
};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSURL};
use objc2_ui_kit::{UIDocumentPickerDelegate, UIDocumentPickerViewController, UIViewController};
use objc2_uniform_type_identifiers::{UTTypeFolder, UTTypeItem};

type PickedPaths = Result<Option<Vec<PathBuf>>>;

thread_local! {
    static ACTIVE: RefCell<Option<Retained<DocumentPickerDelegate>>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIIosDocumentPickerDelegate"]
    #[ivars = RefCell<Option<oneshot::Sender<PickedPaths>>>]
    struct DocumentPickerDelegate;

    unsafe impl NSObjectProtocol for DocumentPickerDelegate {}

    unsafe impl UIDocumentPickerDelegate for DocumentPickerDelegate {
        #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
        fn did_pick(&self, _controller: &UIDocumentPickerViewController, urls: &NSArray<NSURL>) {
            let paths = urls.iter().filter_map(|url| url.to_file_path()).collect();
            self.finish(Ok(Some(paths)));
        }

        #[unsafe(method(documentPickerWasCancelled:))]
        fn cancelled(&self, _controller: &UIDocumentPickerViewController) {
            self.finish(Ok(None));
        }
    }
);

impl DocumentPickerDelegate {
    fn new(mtm: MainThreadMarker, sender: oneshot::Sender<PickedPaths>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(Some(sender)));
        unsafe { msg_send![super(this), init] }
    }

    fn finish(&self, result: PickedPaths) {
        if let Some(sender) = self.ivars().borrow_mut().take() {
            sender.send(result).ok();
        }
        ACTIVE.with(|active| active.borrow_mut().take());
    }
}

pub(super) fn present(
    presenter: &UIViewController,
    directories: bool,
    multiple: bool,
    sender: oneshot::Sender<PickedPaths>,
) {
    let mtm = presenter.mtm();
    let content_type = unsafe { if directories { UTTypeFolder } else { UTTypeItem } };
    let types = NSArray::from_slice(&[content_type]);
    let picker = UIDocumentPickerViewController::initForOpeningContentTypes_asCopy(
        UIDocumentPickerViewController::alloc(mtm),
        &types,
        !directories,
    );
    picker.setAllowsMultipleSelection(multiple);
    let delegate = DocumentPickerDelegate::new(mtm, sender);
    picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    if let Some(previous) = ACTIVE.with(|active| active.borrow_mut().take()) {
        previous.finish(Ok(None));
    }
    ACTIVE.with(|active| *active.borrow_mut() = Some(delegate));
    presenter.presentViewController_animated_completion(&picker, true, None);
}
