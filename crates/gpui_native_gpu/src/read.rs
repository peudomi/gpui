use crate::{GpuError, TextureData};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

#[derive(Default)]
struct Slot {
    result: Option<Result<TextureData, GpuError>>,
    waker: Option<Waker>,
    taken: bool,
}

/// A texture read that finishes when the GPU has copied the texels, whether or not a window
/// draws. Dropping it discards the result.
#[must_use = "dropping a read discards its result"]
pub struct ReadFuture(Arc<Mutex<Slot>>);

impl ReadFuture {
    pub(crate) fn pending() -> (Self, ReadCompleter) {
        let slot = Arc::new(Mutex::new(Slot::default()));
        (Self(slot.clone()), ReadCompleter(Some(slot)))
    }

    pub(crate) fn ready(result: Result<TextureData, GpuError>) -> Self {
        let (future, completer) = Self::pending();
        completer.complete(result);
        future
    }
}

impl Future for ReadFuture {
    type Output = Result<TextureData, GpuError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        #[cfg(target_os = "windows")]
        crate::backend::poll_reads();
        let mut slot = self.0.lock().unwrap_or_else(|error| error.into_inner());
        match slot.result.take() {
            Some(result) => {
                slot.taken = true;
                Poll::Ready(result)
            }
            None if slot.taken => panic!("ReadFuture polled after it finished"),
            None => {
                slot.waker = Some(cx.waker().clone());
                #[cfg(target_os = "windows")]
                crate::backend::wake_later(cx.waker());
                Poll::Pending
            }
        }
    }
}

pub(crate) struct ReadCompleter(Option<Arc<Mutex<Slot>>>);

impl ReadCompleter {
    pub(crate) fn complete(mut self, result: Result<TextureData, GpuError>) {
        self.finish(result);
    }

    fn finish(&mut self, result: Result<TextureData, GpuError>) {
        let Some(slot) = self.0.take() else {
            return;
        };
        let waker = {
            let mut slot = slot.lock().unwrap_or_else(|error| error.into_inner());
            slot.result = Some(result);
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Drop for ReadCompleter {
    fn drop(&mut self) {
        self.finish(Err(GpuError::Dropped));
    }
}
