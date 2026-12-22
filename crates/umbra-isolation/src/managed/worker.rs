//! Worker adapter for independent publication and provider-parent collection.
use super::{
    boot_nanos, invalid,
    publication::{Publication, Route},
};
use std::{
    io,
    time::{Duration, Instant},
};
use umbra_core::managed::{
    CleanupPath, ControlMessage, Participant, ProviderReceipt, RunIdentity, Start, Ticket,
    TicketState,
};
use umbra_core::{ErrorKind, UmbraError};
/// Platform cleanup contract implemented by the worker adapters.
pub use umbra_platform::provider::ManagedCleanup;

/// Worker owns control endpoints, never the platform provider child.
pub struct WorkerCleanup {
    construction: Option<Result<(), String>>,
    construction_deadline: u64,
    run: RunIdentity,
    local: Participant,
    owner: Participant,
    provider: Participant,
    capacity: u64,
    tickets: TicketState,
    routes: Vec<Route>,
    pending_ack: Vec<Option<u64>>,
    retired: Vec<bool>,
    forwarding: Vec<std::collections::VecDeque<Start>>,
    awaiting: Vec<Option<Start>>,
    forwarded: Vec<Start>,
    inventory: Option<Vec<Participant>>,
    receipt: Option<ProviderReceipt>,
    #[cfg(test)]
    before_collection_complete: Option<Box<dyn FnOnce()>>,
}

/// Thread-affine shared cleanup state for the worker run owner and platform proxy.
/// Every user of this handle retains the same ticket and parent-wait receipt.
#[derive(Clone)]
pub struct SharedWorkerCleanup {
    inner: std::rc::Rc<std::cell::RefCell<WorkerCleanup>>,
    run: RunIdentity,
    local: Participant,
}

impl SharedWorkerCleanup {
    /// Require the owner runtime result before publishing prepared, under the GO cutoff.
    pub fn wait_for_construction(&self) -> umbra_core::Result<()> {
        let mut cleanup = self.inner.try_borrow_mut().map_err(error)?;
        loop {
            // A retained success leaves subsequent observer progress on its existing path.
            if let Some(result) = &cleanup.construction {
                #[cfg(feature = "test-managed-construction-failure")]
                if result.is_err() {
                    eprintln!("order: setup result refused prepared");
                }
                return result.clone().map_err(error);
            }
            let progress = cleanup.poll_notifications();
            if let Some(result) = &cleanup.construction {
                #[cfg(feature = "test-managed-construction-failure")]
                if result.is_err() {
                    eprintln!("order: setup result refused prepared");
                }
                return result.clone().map_err(error);
            }
            progress.map_err(error)?;
            if cleanup.tickets.ticket().is_some() {
                return Err(error("cleanup began before owner construction completed"));
            }
            let deadline = cleanup.construction_deadline;
            if boot_nanos().map_err(error)? >= deadline {
                return Err(error("owner construction deadline expired"));
            }
            cleanup
                .wait_for_activity_until(None, deadline)
                .map_err(error)?;
        }
    }

    /// Progress independent notifications while an observer response is pending.
    pub fn observer_progress(&self) -> umbra_core::Result<Option<u64>> {
        let mut cleanup = self.inner.try_borrow_mut().map_err(error)?;
        cleanup.poll_notifications().map_err(error)?;
        Ok(cleanup.tickets.ticket().map(|ticket| ticket.deadline))
    }

    /// Wait for observer I/O or independent cleanup notifications together.
    pub fn observer_wait(&self, channel: &super::Channel, deadline: u64) -> umbra_core::Result<()> {
        self.inner
            .try_borrow_mut()
            .map_err(error)?
            .wait_for_activity(Some((channel, deadline)))
            .map_err(error)
    }

    /// When the guardian ends this worker, from the original cleanup ticket.
    /// None when cleanup has not started or its state cannot be read.
    pub fn worker_cutoff(&self) -> Option<Instant> {
        let cleanup = self.inner.try_borrow().ok()?;
        let cutoffs = cleanup.tickets.ticket()?.cutoffs(cleanup.capacity).ok()?;
        // Read before the boot clock, so a delay between them only shortens it.
        let now = Instant::now();
        let left = cutoffs.fallback.saturating_sub(boot_nanos().ok()?);
        now.checked_add(Duration::from_nanos(left))
    }

    /// Share an enrolled worker's independent notification routes.
    pub fn new(cleanup: WorkerCleanup) -> Self {
        Self {
            run: cleanup.run,
            local: cleanup.local,
            inner: std::rc::Rc::new(std::cell::RefCell::new(cleanup)),
        }
    }

    /// Publish failure and end the registered worker without unwinding owners.
    pub fn fail_stop(
        &self,
        boundary: super::fail_stop::WorkerBoundary,
        failure: &UmbraError,
    ) -> std::io::Result<std::convert::Infallible> {
        boundary.fail_stop_shared(self, failure)
    }

    pub(super) fn belongs_to(&self, run: RunIdentity, local: Participant) -> bool {
        self.run == run && self.local == local
    }
}

impl ManagedCleanup for SharedWorkerCleanup {
    fn provider_receipt(&self) -> Option<umbra_core::managed::ProviderReceipt> {
        self.inner.try_borrow().ok()?.provider_receipt()
    }
    fn start(&mut self) -> umbra_core::Result<Instant> {
        super::executable::startup_observation(
            "cleanup-start-requested",
            Some(umbra_core::managed::Role::Worker),
        );
        self.inner.try_borrow_mut().map_err(error)?.start()
    }
    fn failed(&mut self, failure: &UmbraError) {
        self.inner.borrow_mut().failed(failure);
    }
    fn collect_provider(&mut self) -> umbra_core::Result<Duration> {
        super::executable::startup_observation(
            "provider-collection-begin",
            Some(umbra_core::managed::Role::Worker),
        );
        self.inner
            .try_borrow_mut()
            .map_err(error)?
            .collect_provider()
    }
    fn abandon(&mut self) {
        self.inner.borrow_mut().abandon();
    }
}

fn error(error: impl std::fmt::Display) -> UmbraError {
    UmbraError::new(
        ErrorKind::ProtocolMismatch,
        "managed.cleanup",
        error.to_string(),
    )
}

fn forwarding_cutoff(start: Option<&Start>, deadline: u64) -> io::Result<u64> {
    match start {
        Some(start) => Ok(deadline.min(
            start
                .ticket
                .started
                .checked_add(umbra_core::managed::ACK_NANOS)
                .ok_or_else(|| invalid("forwarding ACK clock overflow"))?,
        )),
        None => Ok(deadline),
    }
}

impl WorkerCleanup {
    pub(super) fn set_construction_deadline(&mut self, deadline: u64) {
        self.construction_deadline = deadline;
    }

    fn collection_complete(&self) -> bool {
        self.receipt.is_some()
            && self.pending_ack.iter().all(Option::is_none)
            && self.awaiting.iter().all(Option::is_none)
            && self.forwarding.iter().all(|queue| queue.is_empty())
    }

    /// Snapshot all remaining routes together after the sequential drain.
    /// A notification ready at this boundary must be processed before return.
    fn collection_routes_ready(&mut self) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let mut descriptors = Vec::new();
        for (index, route) in self.routes.iter_mut().enumerate() {
            if self.retired[index]
                || (route.peer() == self.owner
                    && self.receipt.is_some()
                    && self.awaiting[index].is_none())
            {
                continue;
            }
            let channel = route.channel();
            if !channel.at_frame_boundary() {
                return Ok(true);
            }
            descriptors.push(libc::pollfd {
                fd: channel.stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        // No waiting or new allocation of time: this is the completion boundary.
        let ready = unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, 0) };
        if ready < 0 {
            self.tickets.fail();
            return Err(io::Error::last_os_error());
        }
        Ok(ready != 0)
    }

    pub(super) fn belongs_to(&self, run: RunIdentity, local: Participant) -> bool {
        self.run == run && self.local == local
    }

    fn forward(&mut self, start: Start, source: Participant) -> io::Result<()> {
        if self.forwarded.contains(&start) {
            return Ok(());
        }
        if self.forwarded.len() >= 16 {
            self.tickets.fail();
            return Err(invalid("worker forwarding bound exceeded"));
        }
        self.forwarded.push(start.clone());
        for (index, (route, queue)) in self.routes.iter().zip(&mut self.forwarding).enumerate() {
            if !self.retired[index] && route.peer() != source {
                queue.push_back(start.clone());
            }
        }
        Ok(())
    }

    fn progress_forwarding(&mut self) -> io::Result<()> {
        for index in 0..self.routes.len() {
            if self.retired[index] || self.pending_ack[index].is_some() {
                continue;
            }
            let result = (|| -> io::Result<()> {
                if self.awaiting[index].is_none() {
                    if let Some(start) = self.forwarding[index].pop_front() {
                        self.routes[index]
                            .channel()
                            .queue(&ControlMessage::Start(start.clone()))?;
                        self.awaiting[index] = Some(start);
                    }
                }
                if let Some(start) = &self.awaiting[index] {
                    let deadline = start
                        .ticket
                        .started
                        .checked_add(umbra_core::managed::ACK_NANOS)
                        .ok_or_else(|| invalid("worker forwarding clock overflow"))?
                        .min(self.tickets.ticket().unwrap().deadline);
                    self.routes[index].channel().flush(deadline)?;
                }
                Ok(())
            })();
            if let Err(failure) = result {
                self.tickets.fail();
                if self.routes[index].peer() == self.owner {
                    return Err(failure);
                }
                self.retired[index] = true;
                self.pending_ack[index] = None;
                self.awaiting[index] = None;
                self.forwarding[index].clear();
            }
        }
        Ok(())
    }

    /// Poll independent routes while the worker is running. There is no idle
    /// timeout: only an accepted Start establishes a cleanup deadline. Returned
    /// notifications must be passed to the worker's finish arbitration.
    pub fn poll_notifications(&mut self) -> io::Result<Vec<Start>> {
        let result = self.poll_notifications_inner();
        if result.is_err() {
            self.tickets.fail();
        }
        result
    }

    fn poll_notifications_inner(&mut self) -> io::Result<Vec<Start>> {
        self.progress_forwarding()?;
        let inventory = self.inventory.clone().unwrap_or_else(|| {
            self.routes
                .iter()
                .map(Route::peer)
                .chain([self.local, self.owner, self.provider])
                .collect()
        });
        let mut notifications = Vec::new();
        let mut forwarding = Vec::new();
        for (index, (route, pending)) in self
            .routes
            .iter_mut()
            .zip(&mut self.pending_ack)
            .enumerate()
        {
            if self.retired[index] {
                continue;
            }
            let peer = route.peer();
            if peer == self.owner
                && self.receipt.is_some()
                && self.awaiting[index].is_none()
                && pending.is_none()
            {
                continue;
            }
            let channel = route.channel();
            let deadline = self
                .tickets
                .ticket()
                .map_or(u64::MAX, |ticket| ticket.deadline);
            let deadline = forwarding_cutoff(self.awaiting[index].as_ref(), deadline)?;
            if let Some(ack_deadline) = *pending {
                if !channel.flush(ack_deadline.min(deadline))? {
                    continue;
                }
                *pending = None;
            }
            if !channel.flush(deadline)? {
                continue;
            }
            let Some(message) = receive_runtime(
                channel,
                deadline,
                peer,
                self.owner,
                self.run,
                &mut self.construction,
            )?
            else {
                continue;
            };
            if let ControlMessage::Ack(ack) = message {
                let start = self.awaiting[index]
                    .as_ref()
                    .ok_or_else(|| invalid("unsolicited worker ACK"))?;
                ack.validate(start, peer).map_err(invalid)?;
                if !inventory.contains(&ack.committed.origin) {
                    return Err(invalid("worker ACK has unknown origin"));
                }
                self.tickets
                    .accept(ack.committed.clone(), ack.committed.origin, self.local)
                    .map_err(invalid)?;
                self.awaiting[index] = None;
                continue;
            }
            let ControlMessage::Start(start) = message else {
                return Err(invalid("unexpected idle worker control message"));
            };
            if !inventory.contains(&start.origin) {
                return Err(invalid("idle Start has unknown origin"));
            }
            let ack = self
                .tickets
                .accept(start.clone(), start.origin, self.local)
                .map_err(invalid)?;
            let cutoff = start
                .ticket
                .started
                .checked_add(umbra_core::managed::ACK_NANOS)
                .ok_or_else(|| invalid("idle ACK deadline overflow"))?
                .min(self.tickets.ticket().unwrap().deadline);
            channel.queue(&ControlMessage::Ack(ack))?;
            *pending = Some(cutoff);
            notifications.push(start.clone());
            forwarding.push((peer, start));
        }
        for (peer, start) in forwarding {
            self.forward(start, peer)?;
        }
        Ok(notifications)
    }

    /// Bind all startup identities before Start publication. Rebinding or late
    /// installation fails; full origins remain known even without a direct route.
    pub fn install_inventory(
        &mut self,
        inventory: &super::inventory::Inventory,
        external_caller: bool,
    ) -> io::Result<()> {
        let result = (|| {
            if self.tickets.ticket().is_some() {
                return Err(invalid("inventory after cleanup Start"));
            }
            inventory.validate(self.run, external_caller)?;
            let participants: Vec<_> = inventory.members.iter().map(|m| m.participant).collect();
            if [self.local, self.owner, self.provider]
                .iter()
                .any(|p| !participants.contains(p))
                || self
                    .routes
                    .iter()
                    .any(|route| !participants.contains(&route.peer()))
                || self
                    .inventory
                    .as_ref()
                    .is_some_and(|prior| prior != &participants)
            {
                return Err(invalid("cleanup inventory differs from owned identities"));
            }
            self.inventory = Some(participants);
            Ok(())
        })();
        if result.is_err() {
            self.tickets.fail();
        }
        result
    }

    /// Worker-owned namespace persistence barrier. The callback must persist
    /// through the authoritative namespace and use the supplied absolute cutoff.
    pub fn arm(
        &self,
        startup: &mut super::startup::Startup,
        record: umbra_core::CustodyRecord,
        persist: impl FnOnce(&umbra_core::CustodyRecord, u64) -> io::Result<umbra_core::Sequence>,
    ) -> io::Result<super::startup::Go> {
        if self.local.role != umbra_core::managed::Role::Worker
            || super::process::identity(std::process::id(), self.local.role)? != self.local
        {
            return Err(invalid("Armed persistence outside worker role"));
        }
        startup.persist_armed(self.run, record, persist)
    }

    /// Adopt the owner's one-shot descriptor under the shared startup cutoff.
    /// The authenticated Welcome arrives on the startup control exchange; this
    /// method neither spawns nor adopts provider wait authority.
    pub fn receive_provider(
        &self,
        route: &std::os::unix::net::UnixStream,
        welcome: &umbra_core::provider::Welcome,
        descriptor: &umbra_core::provider::ProviderDescriptor,
        timeout_ms: u64,
        readiness_deadline: u64,
    ) -> io::Result<Option<umbra_core::provider::Client>> {
        Self::receive_offer(
            &super::owner::ProviderOffer {
                run: self.run,
                owner: self.owner,
                provider: self.provider,
                welcome: welcome.clone(),
            },
            self.run,
            route,
            descriptor,
            timeout_ms,
            readiness_deadline,
        )
    }

    /// Receive the owner handoff before building runtime cleanup routes.
    /// Validate the offered run and kernel parent edge before consuming its fd.
    pub fn receive_offer(
        offer: &super::owner::ProviderOffer,
        run: RunIdentity,
        route: &std::os::unix::net::UnixStream,
        descriptor: &umbra_core::provider::ProviderDescriptor,
        timeout_ms: u64,
        readiness_deadline: u64,
    ) -> io::Result<Option<umbra_core::provider::Client>> {
        offer.validate(run)?;
        let welcome = &offer.welcome;
        if boot_nanos()? >= readiness_deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if timeout_ms == 0
            || timeout_ms > 60_000
            || welcome.role != "platform"
            || welcome.id != descriptor.id
            || welcome.role != descriptor.role
            || welcome.version != descriptor.protocol_version
            || !descriptor.capabilities.is_subset(&welcome.capabilities)
            || !welcome
                .capabilities
                .contains(umbra_core::shutdown::CAPABILITY)
        {
            return Err(invalid("invalid worker provider handoff"));
        }
        let Some(stream) = umbra_core::managed_handoff::receive(route)? else {
            return Ok(None);
        };
        let (provider, parent) =
            super::process::identity_with_parent(offer.provider.pid, offer.provider.role)?;
        if provider != offer.provider
            || parent != offer.owner.pid
            || super::process::identity(offer.owner.pid, offer.owner.role)? != offer.owner
        {
            return Err(invalid("provider handoff parent or birth mismatch"));
        }
        Ok(Some(umbra_core::provider::Client::from_connection(
            umbra_core::provider::Connection::new(stream, Duration::from_millis(timeout_ms)),
            welcome.clone(),
        )))
    }

    /// Bind the complete pre-GO identities and independently owned direct routes.
    pub fn new(
        run: RunIdentity,
        local: Participant,
        owner: Participant,
        provider: Participant,
        capacity: u64,
        routes: Vec<Route>,
    ) -> io::Result<Self> {
        for participant in [local, owner, provider] {
            participant.validate().map_err(invalid)?;
        }
        if !routes.iter().any(|route| route.peer() == owner) {
            return Err(invalid("cleanup owner route missing"));
        }
        Ok(Self {
            construction: None,
            construction_deadline: u64::MAX,
            run,
            local,
            owner,
            provider,
            capacity,
            tickets: TicketState::new(run, capacity).map_err(invalid)?,
            pending_ack: vec![None; routes.len()],
            retired: vec![false; routes.len()],
            forwarding: vec![std::collections::VecDeque::new(); routes.len()],
            awaiting: vec![None; routes.len()],
            forwarded: Vec::new(),
            routes,
            inventory: None,
            receipt: None,
            #[cfg(test)]
            before_collection_complete: None,
        })
    }

    fn publish(&mut self, path: CleanupPath) -> io::Result<()> {
        if self.tickets.ticket().is_some() {
            return Ok(());
        }
        let start = Start {
            run: self.run,
            origin: self.local,
            ticket: Ticket::new(boot_nanos()?, path, self.capacity).map_err(invalid)?,
        };
        let mut publication = Publication::begin(
            start,
            self.local,
            self.local,
            &mut self.tickets,
            std::mem::take(&mut self.routes),
        )?;
        if let Some(inventory) = &self.inventory {
            publication.inventory(inventory);
        }
        let result = loop {
            match publication.progress_with(&mut self.tickets, |channel, peer, deadline| {
                receive_runtime(
                    channel,
                    deadline,
                    peer,
                    self.owner,
                    self.run,
                    &mut self.construction,
                )
            }) {
                Ok(true) => {
                    break if publication.failures().is_empty() {
                        Ok(())
                    } else {
                        Err(invalid("Start publication failed"))
                    };
                }
                Ok(false) => {
                    if let Err(error) = publication.wait() {
                        break Err(error);
                    }
                }
                Err(error) => break Err(error),
            }
        };
        let received = publication.received().to_vec();
        self.routes = publication.into_routes();
        for (peer, start) in received {
            self.forward(start, peer)?;
        }
        result
    }

    fn wait_for_collection(&mut self) -> io::Result<()> {
        if self.tickets.ticket().is_none() {
            return Err(invalid("collection before Start"));
        }
        self.wait_for_activity(None)
    }

    fn wait_for_activity(&mut self, external: Option<(&super::Channel, u64)>) -> io::Result<()> {
        self.wait_for_activity_until(external, u64::MAX)
    }

    fn wait_for_activity_until(
        &mut self,
        external: Option<(&super::Channel, u64)>,
        cutoff: u64,
    ) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let mut deadline = self
            .tickets
            .ticket()
            .map_or(cutoff, |ticket| ticket.deadline.min(cutoff));
        let mut descriptors = Vec::new();
        if let Some((channel, cutoff)) = external {
            deadline = deadline.min(cutoff);
            let (fd, writing) = channel.wait_interest();
            descriptors.push(libc::pollfd {
                fd: fd.as_raw_fd(),
                events: if writing { libc::POLLOUT } else { libc::POLLIN },
                revents: 0,
            });
        }
        for (index, route) in self.routes.iter_mut().enumerate() {
            if self.retired[index] {
                continue;
            }
            deadline = forwarding_cutoff(self.awaiting[index].as_ref(), deadline)?;
            if let Some(ack) = self.pending_ack[index] {
                deadline = deadline.min(ack);
            }
            // Queued forwarding can advance locally without a socket event.
            if !self.forwarding[index].is_empty()
                && self.awaiting[index].is_none()
                && self.pending_ack[index].is_none()
            {
                return Ok(());
            }
            let channel = route.channel();
            let writing = channel.written != channel.output.len();
            if !writing && self.receipt.is_some() && self.awaiting[index].is_none() {
                continue;
            }
            descriptors.push(libc::pollfd {
                fd: channel.stream.as_raw_fd(),
                events: if writing { libc::POLLOUT } else { libc::POLLIN },
                revents: 0,
            });
        }
        super::readiness::wait_descriptors(&mut descriptors, deadline)
    }

    fn request(&mut self, message: ControlMessage) -> io::Result<()> {
        let deadline = self
            .tickets
            .ticket()
            .ok_or_else(|| invalid("owner request before Start"))?
            .deadline
            .min(
                boot_nanos()?
                    .checked_add(250_000_000)
                    .ok_or_else(|| invalid("owner publication clock overflow"))?,
            );
        let index = self
            .routes
            .iter()
            .position(|route| route.peer() == self.owner)
            .ok_or_else(|| invalid("owner route lost"))?;
        use std::os::fd::AsRawFd;
        let readiness = super::readiness::Readiness::new()?;
        let channel = self.routes[index].channel();
        let deadline = forwarding_cutoff(self.awaiting[index].as_ref(), deadline)?;
        if let Some(ack_deadline) = self.pending_ack[index] {
            while !channel.flush(ack_deadline.min(deadline))? {
                readiness.wait(channel.stream.as_raw_fd(), true, ack_deadline.min(deadline))?;
            }
            self.pending_ack[index] = None;
        }
        while !channel.flush(deadline)? {
            readiness.wait(channel.stream.as_raw_fd(), true, deadline)?;
        }
        channel.queue(&message)?;
        while !channel.flush(deadline)? {
            readiness.wait(channel.stream.as_raw_fd(), true, deadline)?;
        }
        Ok(())
    }
}

impl ManagedCleanup for WorkerCleanup {
    fn provider_receipt(&self) -> Option<ProviderReceipt> {
        self.receipt
            .as_ref()
            .filter(|receipt| {
                self.collection_complete()
                    && !receipt.failed
                    && receipt.status == 0
                    && !self.tickets.failed()
            })
            .cloned()
    }
    fn start(&mut self) -> umbra_core::Result<Instant> {
        self.publish(CleanupPath::Trusted).map_err(error)?;
        let cutoff = self
            .tickets
            .ticket()
            .unwrap()
            .cutoffs(self.capacity)
            .map_err(error)?
            .cooperative;
        let remaining = cutoff.saturating_sub(boot_nanos().map_err(error)?);
        Instant::now()
            .checked_add(Duration::from_nanos(remaining))
            .ok_or_else(|| error("local deadline overflow"))
    }

    fn failed(&mut self, failure: &UmbraError) {
        self.tickets.fail();
        if self.publish(CleanupPath::Failed).is_ok()
            && self
                .request(ControlMessage::Cancel {
                    run: self.run,
                    reason: failure.to_string(),
                })
                .is_err()
        {
            self.tickets.fail();
        }
    }

    fn collect_provider(&mut self) -> umbra_core::Result<Duration> {
        let began = Instant::now();
        // A receipt does not prove independent routes are drained. Poll them
        // even on a retry with an already stored receipt.
        {
            if self.receipt.is_none() {
                self.request(ControlMessage::Collect { run: self.run })
                    .map_err(error)?;
            }
            let inventory = self.inventory.clone().unwrap_or_else(|| {
                self.routes
                    .iter()
                    .map(Route::peer)
                    .chain([self.local, self.owner, self.provider])
                    .collect()
            });
            loop {
                self.progress_forwarding().map_err(error)?;
                let mut forwarding = Vec::new();
                let mut received_control = false;
                for (index, (route, ack_deadline)) in self
                    .routes
                    .iter_mut()
                    .zip(&mut self.pending_ack)
                    .enumerate()
                {
                    if self.retired[index] {
                        continue;
                    }
                    let peer = route.peer();
                    let channel = route.channel();
                    if let Some(deadline) = *ack_deadline {
                        match channel.flush(deadline.min(self.tickets.ticket().unwrap().deadline)) {
                            Ok(true) => *ack_deadline = None,
                            Ok(false) => continue,
                            Err(failure) => {
                                self.tickets.fail();
                                if peer == self.owner {
                                    return Err(error(failure));
                                }
                                self.retired[index] = true;
                                *ack_deadline = None;
                                self.awaiting[index] = None;
                                self.forwarding[index].clear();
                                continue;
                            }
                        }
                    }
                    if self.receipt.is_some()
                        && peer == self.owner
                        && self.awaiting[index].is_none()
                    {
                        continue;
                    }
                    let deadline = forwarding_cutoff(
                        self.awaiting[index].as_ref(),
                        self.tickets.ticket().unwrap().deadline,
                    )
                    .map_err(error)?;
                    match channel.flush(deadline) {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(failure) => {
                            self.tickets.fail();
                            if peer == self.owner {
                                return Err(error(failure));
                            }
                            self.retired[index] = true;
                            *ack_deadline = None;
                            self.awaiting[index] = None;
                            self.forwarding[index].clear();
                            continue;
                        }
                    }
                    let message = match receive_runtime(
                        channel,
                        deadline,
                        peer,
                        self.owner,
                        self.run,
                        &mut self.construction,
                    ) {
                        Ok(message) => message,
                        Err(failure) => {
                            self.tickets.fail();
                            if peer == self.owner {
                                return Err(error(failure));
                            }
                            self.retired[index] = true;
                            *ack_deadline = None;
                            self.awaiting[index] = None;
                            self.forwarding[index].clear();
                            continue;
                        }
                    };
                    received_control |= message.is_some();
                    match message {
                        None => {}
                        Some(ControlMessage::Start(start)) => {
                            if !inventory.contains(&start.origin) {
                                self.tickets.fail();
                                return Err(error("collection Start has unknown origin"));
                            }
                            let deadline = start
                                .ticket
                                .started
                                .checked_add(umbra_core::managed::ACK_NANOS)
                                .ok_or_else(|| error("collection ACK deadline overflow"))?
                                .min(start.ticket.deadline);
                            let ack = self
                                .tickets
                                .accept(start.clone(), start.origin, self.local)
                                .map_err(error)?;
                            if let Err(failure) = channel.queue(&ControlMessage::Ack(ack)) {
                                self.tickets.fail();
                                if peer == self.owner {
                                    return Err(error(failure));
                                }
                                self.retired[index] = true;
                                *ack_deadline = None;
                                self.awaiting[index] = None;
                                self.forwarding[index].clear();
                                continue;
                            }
                            *ack_deadline = Some(deadline);
                            forwarding.push((peer, start));
                        }
                        Some(ControlMessage::Ack(ack)) => {
                            let Some(start) = self.awaiting[index].as_ref() else {
                                self.tickets.fail();
                                return Err(error("unsolicited collection ACK"));
                            };
                            if let Err(failure) = ack.validate(start, peer) {
                                self.tickets.fail();
                                return Err(error(failure));
                            }
                            if !inventory.contains(&ack.committed.origin) {
                                self.tickets.fail();
                                return Err(error("collection ACK has unknown origin"));
                            }
                            self.tickets
                                .accept(ack.committed.clone(), ack.committed.origin, self.local)
                                .map_err(error)?;
                            self.awaiting[index] = None;
                        }
                        Some(ControlMessage::Collected(receipt)) => {
                            if peer != self.owner
                                || receipt.run != self.run
                                || receipt.owner != self.owner
                                || receipt.provider != self.provider
                            {
                                self.tickets.fail();
                                return Err(error("provider collection identity mismatch"));
                            }
                            self.receipt = Some(receipt);
                        }
                        Some(_) => {
                            self.tickets.fail();
                            return Err(error("unexpected collection control message"));
                        }
                    }
                }
                for (peer, start) in forwarding {
                    self.forward(start, peer).map_err(error)?;
                }
                // Revisit routes after each message, including frames already
                // buffered in Channel, before declaring the collection clean.
                #[cfg(test)]
                if let Some(inject) = self.before_collection_complete.take() {
                    inject();
                }
                if self.collection_complete()
                    && !received_control
                    && !self.collection_routes_ready().map_err(error)?
                {
                    break;
                }
                if !received_control {
                    self.wait_for_collection().map_err(error)?;
                }
            }
        }
        let receipt = self.receipt.as_ref().unwrap();
        super::executable::startup_observation(
            "provider-collection-received",
            Some(umbra_core::managed::Role::Worker),
        );
        #[cfg(feature = "shutdown-witness")]
        umbra_platform::shutdown::witness(serde_json::json!({
            "event": "provider-parent-wait",
            "receipt": receipt,
            "cleanup_failed": receipt.failed || self.tickets.failed(),
        }));
        if receipt.failed || receipt.status != 0 || self.tickets.failed() {
            return Err(error("managed cleanup retained a failure"));
        }
        Ok(began.elapsed())
    }

    fn abandon(&mut self) {
        let failure = error("worker platform dropped before completion");
        self.failed(&failure);
    }
}

fn receive_runtime(
    channel: &mut super::Channel,
    deadline: u64,
    peer: Participant,
    owner: Participant,
    run: RunIdentity,
    construction: &mut Option<Result<(), String>>,
) -> io::Result<Option<ControlMessage>> {
    use super::owner_startup::RuntimeMessage;
    match channel.receive::<RuntimeMessage>(deadline) {
        Ok(Some(RuntimeMessage::Control(message))) => Ok(Some(message)),
        Ok(Some(RuntimeMessage::Construction(result))) => {
            if peer != owner || result.run != run || construction.is_some() {
                return Err(super::invalid("invalid owner construction result"));
            }
            *construction = Some(result.owner_setup);
            Ok(None)
        }
        Ok(None) => Ok(None),
        Err(failure) => match construction {
            Some(Err(primary)) => Err(io::Error::other(primary.clone())),
            _ => Err(failure),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::{
        owner::{Owner, Service},
        process::identity,
        Channel,
    };
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use umbra_core::managed::Role;

    fn setup_fixture() -> (SharedWorkerCleanup, Channel) {
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let run = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (socket, peer) = UnixStream::pair().unwrap();
        let mut worker = WorkerCleanup::new(
            run,
            local,
            owner,
            provider,
            1,
            vec![Route::new(owner, Channel::new(socket).unwrap()).unwrap()],
        )
        .unwrap();
        worker.set_construction_deadline(boot_nanos().unwrap() + 1_000_000_000);
        (
            SharedWorkerCleanup::new(worker),
            Channel::new(peer).unwrap(),
        )
    }

    #[test]
    fn fix_537_worker_cutoff_comes_from_the_original_ticket() {
        let (cleanup, _peer) = setup_fixture();
        assert!(cleanup.worker_cutoff().is_none(), "no cleanup, no cutoff");
        let accept = |started: u64| {
            let mut worker = cleanup.inner.borrow_mut();
            let (run, local) = (worker.run, worker.local);
            let ticket = Ticket::new(started, CleanupPath::Failed, 1).unwrap();
            let start = Start {
                run,
                origin: local,
                ticket,
            };
            worker.tickets.accept(start, local, local).unwrap();
            ticket.cutoffs(1).unwrap().fallback - started
        };
        let now = boot_nanos().unwrap();
        let allowance = accept(now);
        let before = Instant::now();
        let left = cleanup.worker_cutoff().unwrap() - before;
        assert!(left <= Duration::from_nanos(allowance));
        assert!(left > Duration::from_nanos(allowance / 2));
        {
            let _borrowed = cleanup.inner.borrow_mut();
            assert!(cleanup.worker_cutoff().is_none(), "unreadable state");
        }
        // An older ticket wins, and its cutoff has already passed.
        accept(now - 2 * allowance);
        assert!(cleanup.worker_cutoff().unwrap() <= Instant::now());
    }

    fn publish_setup(
        cleanup: &SharedWorkerCleanup,
        peer: &mut Channel,
        result: Result<(), String>,
    ) {
        let worker = cleanup.inner.borrow();
        peer.queue(&super::super::owner_startup::ConstructionResult {
            run: worker.run,
            owner_setup: result,
        })
        .unwrap();
        assert!(peer.flush(worker.construction_deadline).unwrap());
    }

    #[test]
    fn setup_result_is_retained_during_cleanup_publication() {
        let (cleanup, mut peer) = setup_fixture();
        publish_setup(&cleanup, &mut peer, Ok(()));
        let worker = cleanup.inner.borrow();
        let (run, local, owner) = (worker.run, worker.local, worker.owner);
        drop(worker);
        let responder = std::thread::spawn(move || {
            let deadline = boot_nanos().unwrap() + 1_000_000_000;
            let start = loop {
                if let Some(ControlMessage::Start(start)) = peer.receive(deadline).unwrap() {
                    break start;
                }
                peer.wait_until(deadline).unwrap();
            };
            let mut tickets = TicketState::new(run, 1).unwrap();
            let ack = tickets.accept(start, local, owner).unwrap();
            peer.queue(&ControlMessage::Ack(ack)).unwrap();
            while !peer.flush(deadline).unwrap() {
                peer.wait_until(deadline).unwrap();
            }
            peer
        });
        let result = cleanup.inner.borrow_mut().publish(CleanupPath::Failed);
        let _peer = responder.join().unwrap();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(cleanup.inner.borrow().construction, Some(Ok(())));
    }

    #[test]
    fn setup_result_retained_success_preserves_start_progress() {
        let (cleanup, mut peer) = setup_fixture();
        publish_setup(&cleanup, &mut peer, Ok(()));
        cleanup.wait_for_construction().unwrap();
        let worker = cleanup.inner.borrow();
        let start = Start {
            run: worker.run,
            origin: worker.owner,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Failed, 1).unwrap(),
        };
        peer.queue(&ControlMessage::Start(start.clone())).unwrap();
        assert!(peer.flush(start.ticket.deadline).unwrap());
        drop(worker);
        cleanup.wait_for_construction().unwrap();
        assert_eq!(
            cleanup.observer_progress().unwrap(),
            Some(start.ticket.deadline)
        );
        cleanup.wait_for_construction().unwrap();
    }

    #[test]
    fn setup_result_missing_with_cleanup_refuses_prepared() {
        let (cleanup, mut peer) = setup_fixture();
        let worker = cleanup.inner.borrow();
        let start = Start {
            run: worker.run,
            origin: worker.owner,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Failed, 1).unwrap(),
        };
        peer.queue(&ControlMessage::Start(start.clone())).unwrap();
        assert!(peer.flush(start.ticket.deadline).unwrap());
        drop(worker);
        assert!(cleanup.wait_for_construction().is_err());
        assert_eq!(cleanup.inner.borrow().tickets.ticket(), Some(start.ticket));
    }

    #[test]
    fn setup_result_failure_survives_peer_error() {
        let (cleanup, mut peer) = setup_fixture();
        publish_setup(&cleanup, &mut peer, Err("forced setup failure".to_owned()));
        peer.handoff_stream()
            .unwrap()
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        drop(peer);
        let error = cleanup.wait_for_construction().unwrap_err().to_string();
        assert!(error.contains("forced setup failure"), "{error}");
    }

    #[test]
    fn setup_result_decodes_success_and_failure() {
        for result in [Ok(()), Err("forced setup failure".to_owned())] {
            let (cleanup, mut peer) = setup_fixture();
            publish_setup(&cleanup, &mut peer, result.clone());
            assert_eq!(cleanup.wait_for_construction().is_ok(), result.is_ok());
            assert_eq!(cleanup.inner.borrow().construction, Some(result));
        }
    }

    #[test]
    fn setup_result_rejects_identity_mismatch() {
        let (cleanup, mut peer) = setup_fixture();
        let wrong_run = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000002","generation":1}"#,
        )
        .unwrap();
        peer.queue(&super::super::owner_startup::ConstructionResult {
            run: wrong_run,
            owner_setup: Ok(()),
        })
        .unwrap();
        assert!(peer.flush(u64::MAX).unwrap());
        assert!(cleanup.wait_for_construction().is_err());
        assert!(cleanup.inner.borrow().construction.is_none());
    }

    #[test]
    fn setup_result_rejects_duplicate() {
        let (cleanup, mut peer) = setup_fixture();
        publish_setup(&cleanup, &mut peer, Ok(()));
        cleanup.wait_for_construction().unwrap();
        publish_setup(&cleanup, &mut peer, Ok(()));
        assert!(cleanup.observer_progress().is_err());
    }

    #[test]
    fn setup_result_requires_result_before_peer_end() {
        let (cleanup, peer) = setup_fixture();
        peer.handoff_stream()
            .unwrap()
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        drop(peer);
        assert!(cleanup.wait_for_construction().is_err());
    }

    #[test]
    fn setup_result_retained_success_survives_callback_delay_and_peer_end() {
        let (cleanup, mut peer) = setup_fixture();
        publish_setup(&cleanup, &mut peer, Ok(()));
        cleanup.wait_for_construction().unwrap();
        cleanup.inner.borrow_mut().construction_deadline = 0;
        peer.handoff_stream()
            .unwrap()
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        drop(peer);
        cleanup.wait_for_construction().unwrap();
        // The existing observer progress path still reports the peer failure.
        assert!(cleanup.observer_progress().is_err());
    }

    #[test]
    fn setup_result_missing_at_deadline_refuses_prepared() {
        let (cleanup, _peer) = setup_fixture();
        cleanup.inner.borrow_mut().construction_deadline = 0;
        assert!(cleanup.wait_for_construction().is_err());
        assert!(cleanup.inner.borrow().construction.is_none());
    }

    #[test]
    fn closed_caller_route_does_not_prevent_owner_collection() {
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let caller = Participant {
            role: Role::Caller,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (owner_socket, owner_peer) = UnixStream::pair().unwrap();
        let (caller_socket, caller_peer) = UnixStream::pair().unwrap();
        let mut worker = WorkerCleanup::new(
            run,
            local,
            owner,
            provider,
            1,
            vec![
                Route::new(caller, Channel::new(caller_socket).unwrap()).unwrap(),
                Route::new(owner, Channel::new(owner_socket).unwrap()).unwrap(),
            ],
        )
        .unwrap();
        let start = Start {
            run,
            origin: local,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Trusted, 1).unwrap(),
        };
        worker.tickets.accept(start.clone(), local, local).unwrap();
        drop(caller_peer);
        let deadline = start.ticket.deadline;
        std::thread::scope(|scope| {
            let peer = scope.spawn(move || {
                let mut channel = Channel::new(owner_peer).unwrap();
                loop {
                    if let Some(message) = channel.receive::<ControlMessage>(deadline).unwrap() {
                        assert!(matches!(message, ControlMessage::Collect { run: found } if found == run));
                        break;
                    }
                    assert!(boot_nanos().unwrap() < deadline);
                    std::thread::yield_now();
                }
                channel.queue(&ControlMessage::Collected(ProviderReceipt {
                    run, owner, provider, status: 0, failed: false,
                })).unwrap();
                while !channel.flush(deadline).unwrap() { std::thread::yield_now(); }
            });
            assert!(
                worker.collect_provider().is_err(),
                "closed caller remains failed"
            );
            peer.join().unwrap();
        });
        assert!(
            worker.receipt.is_some(),
            "live owner must still be collected"
        );
        assert!(
            worker.provider_receipt().is_none(),
            "failure must remain sticky"
        );
        assert_eq!(worker.tickets.ticket(), Some(start.ticket));
    }

    #[test]
    fn stored_receipt_waits_for_exchange_drain_on_retry() {
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (socket, peer) = UnixStream::pair().unwrap();
        let mut worker = WorkerCleanup::new(
            run,
            local,
            owner,
            provider,
            1,
            vec![Route::new(owner, Channel::new(socket).unwrap()).unwrap()],
        )
        .unwrap();
        let start = Start {
            run,
            origin: owner,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Trusted, 1).unwrap(),
        };
        let ack = worker.tickets.accept(start.clone(), owner, local).unwrap();
        worker.routes[0]
            .channel()
            .queue(&ControlMessage::Ack(ack.clone()))
            .unwrap();
        worker.pending_ack[0] = Some(start.ticket.started + umbra_core::managed::ACK_NANOS);
        worker.receipt = Some(ProviderReceipt {
            run,
            owner,
            provider,
            status: 0,
            failed: false,
        });
        assert!(
            worker.provider_receipt().is_none(),
            "receipt arrival is not exchange completion"
        );
        worker.collect_provider().unwrap();
        assert!(worker.provider_receipt().is_some());
        let mut peer = Channel::new(peer).unwrap();
        assert!(
            matches!(peer.receive::<ControlMessage>(start.ticket.deadline).unwrap(),
            Some(ControlMessage::Ack(found)) if found == ack)
        );
        assert!(
            peer.receive::<ControlMessage>(start.ticket.deadline)
                .unwrap()
                .is_none(),
            "receipt retry must not issue another Collect"
        );
    }

    #[test]
    fn observer_wait_wakes_for_independent_cleanup() {
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (socket, peer) = UnixStream::pair().unwrap();
        let cleanup = SharedWorkerCleanup::new(
            WorkerCleanup::new(
                run,
                local,
                owner,
                provider,
                1,
                vec![Route::new(owner, Channel::new(socket).unwrap()).unwrap()],
            )
            .unwrap(),
        );
        let (observer, _silent_observer) = UnixStream::pair().unwrap();
        let observer = Channel::new(observer).unwrap();
        let start = Start {
            run,
            origin: owner,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Failed, 1).unwrap(),
        };
        let mut peer = Channel::new(peer).unwrap();
        peer.queue(&ControlMessage::Start(start.clone())).unwrap();
        assert!(peer.flush(start.ticket.deadline).unwrap());
        let cutoff = boot_nanos().unwrap() + 1_000_000_000;
        cleanup.observer_wait(&observer, cutoff).unwrap();
        assert!(
            boot_nanos().unwrap() < cutoff,
            "cleanup route must wake a silent observer"
        );
        assert_eq!(
            cleanup.observer_progress().unwrap(),
            Some(start.ticket.deadline)
        );
    }

    #[test]
    fn forwarded_ack_uses_original_ack_cutoff_not_collection_deadline() {
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (socket, _silent_peer) = UnixStream::pair().unwrap();
        let mut worker = WorkerCleanup::new(
            run,
            local,
            owner,
            provider,
            1,
            vec![Route::new(owner, Channel::new(socket).unwrap()).unwrap()],
        )
        .unwrap();
        let start = Start {
            run,
            origin: local,
            ticket: Ticket::new(
                boot_nanos().unwrap() - umbra_core::managed::ACK_NANOS - 1_000_000,
                CleanupPath::Trusted,
                1,
            )
            .unwrap(),
        };
        assert!(start.ticket.deadline > boot_nanos().unwrap());
        worker.tickets.accept(start.clone(), local, local).unwrap();
        // Models a completely written Start whose peer never acknowledged it.
        worker.awaiting[0] = Some(start);
        assert_eq!(
            worker.poll_notifications().unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(worker.tickets.failed());
    }

    #[test]
    fn idle_owner_start_ack_precedes_collect() {
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (worker_socket, owner_socket) = UnixStream::pair().unwrap();
        let mut worker = WorkerCleanup::new(
            run,
            local,
            owner,
            provider,
            1,
            vec![Route::new(owner, Channel::new(worker_socket).unwrap()).unwrap()],
        )
        .unwrap();
        assert!(worker.poll_notifications().unwrap().is_empty());
        assert!(
            worker.tickets.ticket().is_none(),
            "idle polling must not start a timer"
        );
        let start = Start {
            run,
            origin: owner,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Failed, 1).unwrap(),
        };
        let deadline = start.ticket.started + umbra_core::managed::ACK_NANOS;
        let mut channel = Channel::new(owner_socket).unwrap();
        channel
            .queue(&ControlMessage::Start(start.clone()))
            .unwrap();
        while !channel.flush(deadline).unwrap() {
            std::thread::yield_now();
        }
        loop {
            let notifications = worker.poll_notifications().unwrap();
            if !notifications.is_empty() {
                assert_eq!(notifications, vec![start.clone()]);
                break;
            }
            assert!(boot_nanos().unwrap() < deadline);
        }
        assert!(worker.pending_ack[0].is_some());
        std::thread::scope(|scope| {
            let peer = scope.spawn(|| {
                let receive = |channel: &mut Channel| loop {
                    if let Some(message) = channel.receive::<ControlMessage>(deadline).unwrap() {
                        break message;
                    }
                    std::thread::yield_now();
                };
                let ControlMessage::Ack(ack) = receive(&mut channel) else { panic!("ACK must precede Collect"); };
                assert_eq!(ack.committed, start);
                assert_eq!(ack.recipient, local);
                assert!(matches!(receive(&mut channel), ControlMessage::Collect { run: found } if found == run));
                channel.queue(&ControlMessage::Collected(ProviderReceipt {
                    run, owner, provider, status: 0, failed: false,
                })).unwrap();
                while !channel.flush(deadline).unwrap() { std::thread::yield_now(); }
            });
            assert!(
                worker.collect_provider().is_err(),
                "failure must survive a success receipt"
            );
            peer.join().unwrap();
        });
        assert!(worker.receipt.is_some());
        assert!(worker.pending_ack[0].is_none());
    }

    #[test]
    fn collection_drains_failed_start_buffered_after_owner_receipt() {
        buffered_collection_failure(false, false);
    }

    #[test]
    fn stored_receipt_drains_buffered_independent_failure() {
        buffered_collection_failure(true, false);
    }

    #[test]
    fn collection_drains_start_arriving_after_route_scan() {
        buffered_collection_failure(true, true);
    }

    fn buffered_collection_failure(stored_receipt: bool, late: bool) {
        // Both messages are buffered before collection; owner route is visited first.
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let guardian = Participant {
            role: Role::Guardian,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (worker_owner, owner_socket) = UnixStream::pair().unwrap();
        let (worker_guardian, guardian_socket) = UnixStream::pair().unwrap();
        // Keep the scripted peers enrolled until collection returns; this case
        // measures notification ordering rather than an additional peer loss.
        let _peer_lifetime = (
            owner_socket.try_clone().unwrap(),
            guardian_socket.try_clone().unwrap(),
        );
        let mut worker = WorkerCleanup::new(
            run,
            local,
            owner,
            provider,
            1,
            vec![
                Route::new(owner, Channel::new(worker_owner).unwrap()).unwrap(),
                Route::new(guardian, Channel::new(worker_guardian).unwrap()).unwrap(),
            ],
        )
        .unwrap();
        let original = Start {
            run,
            origin: local,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Trusted, 1).unwrap(),
        };
        worker
            .tickets
            .accept(original.clone(), local, local)
            .unwrap();
        let deadline = original.ticket.started + umbra_core::managed::ACK_NANOS;
        let notification = Start {
            run,
            origin: guardian,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Failed, 1).unwrap(),
        };
        let mut owner_channel = Channel::new(owner_socket).unwrap();
        let mut guardian_channel = Channel::new(guardian_socket).unwrap();
        let receipt = ProviderReceipt {
            run,
            owner,
            provider,
            status: 0,
            failed: false,
        };
        if stored_receipt {
            worker.receipt = Some(receipt);
        } else {
            owner_channel
                .queue(&ControlMessage::Collected(receipt))
                .unwrap();
        }
        if late {
            let mut sender = Channel::new(guardian_channel.stream.try_clone().unwrap()).unwrap();
            let notification = notification.clone();
            worker.before_collection_complete = Some(Box::new(move || {
                sender.queue(&ControlMessage::Start(notification)).unwrap();
                assert!(sender.flush(deadline).unwrap());
            }));
        } else {
            guardian_channel
                .queue(&ControlMessage::Start(notification.clone()))
                .unwrap();
        }
        assert!(owner_channel.flush(deadline).unwrap());
        assert!(guardian_channel.flush(deadline).unwrap());
        let done = std::sync::atomic::AtomicBool::new(false);
        let result = std::thread::scope(|scope| {
            let peer = scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    assert!(
                        boot_nanos().unwrap() < deadline,
                        "collection forwarding exceeded existing ACK cutoff"
                    );
                    if let Some(message) =
                        owner_channel.receive::<ControlMessage>(deadline).unwrap()
                    {
                        match message {
                            ControlMessage::Collect { run: found } => assert_eq!(found, run),
                            ControlMessage::Start(forwarded) => {
                                assert_eq!(forwarded, notification);
                                let mut tickets = TicketState::new(run, 1).unwrap();
                                tickets.accept(original.clone(), local, owner).unwrap();
                                let ack = tickets.accept(forwarded, guardian, owner).unwrap();
                                owner_channel.queue(&ControlMessage::Ack(ack)).unwrap();
                                while !owner_channel.flush(deadline).unwrap() {
                                    std::thread::yield_now();
                                }
                            }
                            _ => panic!("unexpected worker message"),
                        }
                    }
                    std::thread::yield_now();
                }
            });
            let result = worker.collect_provider();
            done.store(true, std::sync::atomic::Ordering::Release);
            peer.join().unwrap();
            result
        });
        let failure =
            result.expect_err("buffered failed Start must prevent false clean collection");
        assert_eq!(
            failure.to_string(),
            error("managed cleanup retained a failure").to_string()
        );
        assert!(worker.tickets.failed(), "failed Start must be committed");
        assert!(worker.receipt.is_some());
        assert_eq!(worker.tickets.ticket(), Some(original.ticket));
        assert!(
            matches!(guardian_channel.receive::<ControlMessage>(deadline).unwrap(),
            Some(ControlMessage::Ack(ack)) if ack.start == notification)
        );
    }

    #[test]
    fn unsolicited_collection_ack_remains_failed_on_retry() {
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let guardian = Participant {
            role: Role::Guardian,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (worker_owner, _owner_socket) = UnixStream::pair().unwrap();
        let (worker_guardian, guardian_socket) = UnixStream::pair().unwrap();
        let mut worker = WorkerCleanup::new(
            run,
            local,
            owner,
            provider,
            1,
            vec![
                Route::new(owner, Channel::new(worker_owner).unwrap()).unwrap(),
                Route::new(guardian, Channel::new(worker_guardian).unwrap()).unwrap(),
            ],
        )
        .unwrap();
        let original = Start {
            run,
            origin: local,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Trusted, 1).unwrap(),
        };
        worker
            .tickets
            .accept(original.clone(), local, local)
            .unwrap();
        worker.receipt = Some(ProviderReceipt {
            run,
            owner,
            provider,
            status: 0,
            failed: false,
        });
        let mut peer_tickets = TicketState::new(run, 1).unwrap();
        let ack = peer_tickets
            .accept(original.clone(), local, guardian)
            .unwrap();
        let mut channel = Channel::new(guardian_socket).unwrap();
        channel.queue(&ControlMessage::Ack(ack)).unwrap();
        assert!(channel.flush(original.ticket.deadline).unwrap());
        let first = worker.collect_provider().unwrap_err();
        assert!(
            first.to_string().contains("unsolicited collection ACK"),
            "{first}"
        );
        assert!(
            worker.collect_provider().is_err(),
            "quiet retry must retain the collection failure"
        );
        assert!(
            worker.provider_receipt().is_none(),
            "failed exchange cannot expose a clean receipt"
        );
    }

    #[test]
    fn collection_commits_independent_start_before_ack_and_retains_failure() {
        // Live control sockets with a scripted owner receipt: the owner withholds
        // its receipt until the guardian has received the worker's ACK.
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let guardian = Participant {
            role: Role::Guardian,
            ..local
        };
        let provider = Participant {
            role: Role::Provider,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (worker_owner, owner_socket) = UnixStream::pair().unwrap();
        let (worker_guardian, guardian_socket) = UnixStream::pair().unwrap();
        // Keep the scripted peers enrolled until collection returns; this case
        // measures notification ordering rather than an additional peer loss.
        let _peer_lifetime = (
            owner_socket.try_clone().unwrap(),
            guardian_socket.try_clone().unwrap(),
        );
        let mut worker = WorkerCleanup::new(
            run,
            local,
            owner,
            provider,
            1,
            vec![
                Route::new(owner, Channel::new(worker_owner).unwrap()).unwrap(),
                Route::new(guardian, Channel::new(worker_guardian).unwrap()).unwrap(),
            ],
        )
        .unwrap();
        let original = Start {
            run,
            origin: local,
            ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Trusted, 1).unwrap(),
        };
        worker
            .tickets
            .accept(original.clone(), local, local)
            .unwrap();
        std::thread::scope(|scope| {
            let peer = scope.spawn(|| {
                let deadline = boot_nanos().unwrap() + 2_000_000_000;
                let mut owner_channel = Channel::new(owner_socket).unwrap();
                let mut guardian_channel = Channel::new(guardian_socket).unwrap();
                loop {
                    if let Some(message) = owner_channel.receive::<ControlMessage>(deadline).unwrap() {
                        assert!(matches!(message, ControlMessage::Collect { run: found } if found == run));
                        break;
                    }
                    std::thread::yield_now();
                }
                let notification = Start {
                    run, origin: guardian,
                    ticket: Ticket::new(boot_nanos().unwrap(), CleanupPath::Failed, 1).unwrap(),
                };
                guardian_channel.queue(&ControlMessage::Start(notification.clone())).unwrap();
                while !guardian_channel.flush(deadline).unwrap() { std::thread::yield_now(); }
                loop {
                    if let Some(message) = guardian_channel.receive::<ControlMessage>(deadline).unwrap() {
                        let ControlMessage::Ack(ack) = message else { panic!("expected ACK"); };
                        assert_eq!(ack.start, notification);
                        assert_eq!(ack.committed, original);
                        assert_eq!(ack.recipient, local);
                        break;
                    }
                    std::thread::yield_now();
                }
                loop {
                    if let Some(message) = owner_channel.receive::<ControlMessage>(deadline).unwrap() {
                        let ControlMessage::Start(forwarded) = message else { panic!("expected forwarded Start"); };
                        assert_eq!(forwarded, notification);
                        let mut tickets = TicketState::new(run, 1).unwrap();
                        tickets.accept(original.clone(), local, owner).unwrap();
                        let ack = tickets.accept(forwarded, guardian, owner).unwrap();
                        owner_channel.queue(&ControlMessage::Ack(ack)).unwrap();
                        while !owner_channel.flush(deadline).unwrap() { std::thread::yield_now(); }
                        break;
                    }
                    std::thread::yield_now();
                }
                owner_channel.queue(&ControlMessage::Collected(ProviderReceipt {
                    run, owner, provider, status: 0, failed: false,
                })).unwrap();
                while !owner_channel.flush(deadline).unwrap() { std::thread::yield_now(); }
            });
            assert!(worker.collect_provider().is_err());
            peer.join().unwrap();
        });
        assert!(
            worker.receipt.is_some(),
            "collection must consume the owner receipt"
        );
        assert!(
            worker.tickets.failed(),
            "later successful receipt cannot clear Start failure"
        );
        assert_eq!(worker.tickets.ticket(), Some(original.ticket));
    }

    #[test]
    fn worker_failure_gets_real_owner_wait_without_erasing_failure() {
        let (cancellation, input) = UnixStream::pair().unwrap();
        let child = Command::new("/bin/cat")
            .stdin(Stdio::from(OwnedFd::from(input)))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let provider = identity(child.id(), Role::Provider).unwrap();
        let local = identity(std::process::id(), Role::Worker).unwrap();
        let owner_identity = Participant {
            role: Role::CleanupOwner,
            ..local
        };
        let run: RunIdentity = serde_json::from_str(
            r#"{"nonce":"00000000-0000-0000-0000-000000000001","generation":1}"#,
        )
        .unwrap();
        let (worker_channel, owner_channel) = UnixStream::pair().unwrap();
        let owner = match Owner::new(owner_identity, run, 1, child, cancellation, vec![]) {
            Ok(owner) => owner,
            Err((error, mut child, cancellation, _)) => {
                drop(cancellation);
                let _ = child.kill();
                let _ = child.wait();
                panic!("{error}");
            }
        };
        let mut service =
            match Service::new(owner, local, provider, Channel::new(owner_channel).unwrap()) {
                Ok(service) => service,
                Err(failure) => {
                    let (error, owner, _) = *failure;
                    let mut child = owner.into_child();
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{error}");
                }
            };
        std::thread::scope(|scope| {
            let server = scope.spawn(move || {
                let deadline = boot_nanos().unwrap() + 3_000_000_000;
                let outcome = loop {
                    match service.poll() {
                        Ok(true) => break Ok(()),
                        Ok(false) if boot_nanos().unwrap() < deadline => {
                            std::thread::sleep(Duration::from_millis(1))
                        }
                        Ok(false) => break Err(io::Error::from(io::ErrorKind::TimedOut)),
                        Err(error) => break Err(error),
                    }
                };
                let owner = service.into_owner();
                let failed = owner.failed();
                let mut child = owner.into_child();
                if outcome.is_err() {
                    let _ = child.kill();
                }
                let status = child.wait().unwrap();
                (outcome, failed, status)
            });
            let mut worker = WorkerCleanup::new(
                run,
                local,
                owner_identity,
                provider,
                1,
                vec![Route::new(owner_identity, Channel::new(worker_channel).unwrap()).unwrap()],
            )
            .unwrap();
            let started = worker.start();
            worker.failed(&error("injected worker transport loss"));
            let collected = worker.collect_provider();
            drop(worker);
            let (outcome, failed, status) = server.join().unwrap();
            started.unwrap();
            outcome.unwrap();
            assert!(failed);
            assert!(status.success());
            assert!(
                collected.is_err(),
                "successful wait must retain the triggering failure"
            );
        });
    }
}
