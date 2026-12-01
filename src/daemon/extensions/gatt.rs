use super::super::*;
use futures_channel::oneshot;
use std::time::Duration;

const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";

struct Pending<R> {
    key: u8,
    sender: RefCell<Option<oneshot::Sender<R>>>,
}

struct Replies<R> {
    pending: RefCell<Option<Rc<Pending<R>>>>,
}

impl<R> Default for Replies<R> {
    fn default() -> Self {
        Self {
            pending: RefCell::new(None),
        }
    }
}

struct Request<'a, R> {
    replies: &'a Replies<R>,
    pending: Rc<Pending<R>>,
}

impl<R> Drop for Request<'_, R> {
    fn drop(&mut self) {
        let current = self
            .replies
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|pending| Rc::ptr_eq(pending, &self.pending));
        if current {
            self.replies.cancel();
        }
    }
}

impl<R> Replies<R> {
    fn begin(&self, key: u8) -> Result<(oneshot::Receiver<R>, Request<'_, R>)> {
        if self.pending.borrow().is_some() {
            return Err("A GATT query is already in progress".into());
        }
        let (sender, receiver) = oneshot::channel();
        let pending = Rc::new(Pending {
            key,
            sender: RefCell::new(Some(sender)),
        });
        *self.pending.borrow_mut() = Some(pending.clone());
        Ok((
            receiver,
            Request {
                replies: self,
                pending,
            },
        ))
    }

    fn deliver(&self, key: u8, reply: R) {
        let matches = self
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|pending| pending.key == key);
        if matches {
            let pending = self.pending.borrow_mut().take().unwrap();
            if let Some(sender) = pending.sender.borrow_mut().take() {
                let _ = sender.send(reply);
            };
        }
    }

    fn cancel(&self) {
        if let Some(pending) = self.pending.borrow_mut().take() {
            pending.sender.borrow_mut().take();
        }
    }
}

pub(crate) struct GattSession<R> {
    pub owner: String,
    pub rx: String,
    pub tx: String,
    pub alive: Cell<bool>,
    pub subscribed: Cell<bool>,
    description: String,
    replies: Replies<R>,
}

impl<R> GattSession<R> {
    pub fn new(owner: String, rx: String, tx: String, description: &str) -> Self {
        Self {
            owner,
            rx,
            tx,
            alive: Cell::new(true),
            subscribed: Cell::new(false),
            description: description.into(),
            replies: Replies::default(),
        }
    }

    fn closed(&self) -> Box<dyn std::error::Error> {
        format!("{} control connection was closed", self.description).into()
    }

    pub async fn send(&self, system: &gio::DBusConnection, frame: &[u8]) -> Result<()> {
        if !self.alive.get() {
            return Err(self.closed());
        }
        call(
            system,
            &self.owner,
            &self.tx,
            CHARACTERISTIC,
            "WriteValue",
            (frame, HashMap::from([("type", "request".to_variant())])).to_variant(),
        )
        .await?;
        Ok(())
    }

    pub async fn write(&self, system: &gio::DBusConnection, frame: &[u8]) -> Result<()> {
        self.send(system, frame).await?;
        if !self.alive.get() {
            return Err(self.closed());
        }
        Ok(())
    }

    pub async fn subscribe(&self, system: &gio::DBusConnection) -> Result<()> {
        if self.subscribed.replace(true) {
            return Ok(());
        }
        if let Err(error) = call(
            system,
            &self.owner,
            &self.rx,
            CHARACTERISTIC,
            "StartNotify",
            ().to_variant(),
        )
        .await
        {
            self.subscribed.set(false);
            return Err(error);
        }
        Ok(())
    }

    pub async fn resubscribe(&self, system: &gio::DBusConnection) -> Result<()> {
        let previous = self.subscribed.replace(false);
        let result = self.subscribe(system).await;
        if result.is_err() {
            self.subscribed.set(previous);
        }
        result
    }

    pub async fn query(
        &self,
        system: &gio::DBusConnection,
        key: u8,
        frame: &[u8],
        timeout: Duration,
        timeout_message: &str,
    ) -> Result<R> {
        let (receiver, _request) = self.replies.begin(key)?;
        self.write(system, frame).await?;
        futures_lite::future::race(async { receiver.await.map_err(|_| self.closed()) }, async {
            glib::timeout_future(timeout).await;
            Err(timeout_message.into())
        })
        .await
    }

    pub fn deliver(&self, key: u8, reply: R) {
        self.replies.deliver(key, reply);
    }

    pub fn cancel_queries(&self) {
        self.replies.cancel();
    }

    pub fn invalidate(&self) -> bool {
        self.alive.set(false);
        self.replies.cancel();
        self.subscribed.replace(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::future::block_on;

    #[test]
    fn replies_match_queries_and_old_guards_do_not_cancel_new_requests() {
        let replies = Replies::default();
        let (first, first_guard) = replies.begin(1).unwrap();
        assert!(replies.begin(2).is_err());
        replies.deliver(2, 10);
        assert!(replies.pending.borrow().is_some());
        replies.deliver(1, 20);
        assert_eq!(block_on(first).unwrap(), 20);
        let (second, second_guard) = replies.begin(2).unwrap();
        drop(first_guard);
        replies.deliver(2, 30);
        assert_eq!(block_on(second).unwrap(), 30);
        drop(second_guard);
    }

    #[test]
    fn cancellation_and_invalidation_release_pending_queries() {
        let link = GattSession::<u8>::new(":1.2".into(), "/rx".into(), "/tx".into(), "Test");
        let (receiver, request) = link.replies.begin(1).unwrap();
        drop(request);
        assert!(block_on(receiver).is_err());
        let (receiver, _request) = link.replies.begin(2).unwrap();
        link.subscribed.set(true);
        link.cancel_queries();
        assert!(block_on(receiver).is_err());
        assert!(link.alive.get());
        assert!(link.subscribed.get());
        let (receiver, _request) = link.replies.begin(3).unwrap();
        assert!(link.invalidate());
        assert!(!link.alive.get());
        assert!(block_on(receiver).is_err());
    }
}
