use std::future::Future;

use tokio::sync::watch;

#[derive(Clone, Debug)]
pub struct CancelToken {
    rx: watch::Receiver<bool>,
}

#[derive(Debug)]
pub struct CancelHandle {
    tx: watch::Sender<bool>,
}

pub fn cancel_pair() -> (CancelHandle, CancelToken) {
    let (tx, rx) = watch::channel(false);
    (CancelHandle { tx }, CancelToken { rx })
}

impl CancelHandle {
    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    pub fn token(&self) -> CancelToken {
        CancelToken {
            rx: self.tx.subscribe(),
        }
    }
}

impl CancelToken {
    pub fn is_canceled(&self) -> bool {
        *self.rx.borrow()
    }

    pub fn cancelled(&self) -> impl Future<Output = ()> + Send + '_ {
        let mut rx = self.rx.clone();
        async move {
            if *rx.borrow_and_update() {
                return;
            }
            loop {
                match rx.changed().await {
                    Ok(()) => {
                        if *rx.borrow() {
                            return;
                        }
                    }
                    Err(_) => {
                        std::future::pending::<()>().await;
                    }
                }
            }
        }
    }
}
