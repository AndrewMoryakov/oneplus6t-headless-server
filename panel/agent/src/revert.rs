//! A change that could lock someone out undoes itself unless it is kept: a
//! timer for the running system and a unit for the case of a reboot.
use crate::util::*;

pub const STATE: &str = "/var/lib/phone-panel";
pub const SECONDS: u64 = 90;

pub struct Change {
    /// "sshd" or "nft": names the state files and units
    pub name: &'static str,
    /// the file the change is made to
    pub file: &'static str,
    /// the service that reads it
    pub service: &'static str,
    /// "Before" or "After" that service, for the unit that undoes at boot
    pub order: &'static str,
    /// timer unit for the running system
    pub timer: &'static str,
    /// unit that undoes the change at boot
    pub boot: &'static str,
}

impl Change {
    fn pending_path(&self) -> String {
        format!("{STATE}/{}-pending", self.name)
    }
    fn previous_path(&self) -> String {
        format!("{STATE}/{}-previous", self.name)
    }
    fn script_path(&self) -> String {
        format!("{STATE}/{}-revert.sh", self.name)
    }

    pub fn script(&self) -> String {
        let (previous, pending) = (self.previous_path(), self.pending_path());
        let (file, service) = (self.file, self.service);
        format!(
            "#!/bin/sh\n\
             # restores what the panel replaced, unless the change was confirmed\n\
             if [ -f {previous} ]; then cp {previous} {file}; else rm -f {file}; fi\n\
             rm -f {previous} {pending}\n\
             # never wait here: at boot this runs before {service}, and waiting would deadlock.\n\
             # A service that is not running yet is left alone.\n\
             systemctl --no-block try-reload-or-restart {service}\n"
        )
    }

    /// The same for a change made by commands rather than in a file of its own.
    pub fn script_of(&self, undo: &str) -> String {
        let (previous, pending) = (self.previous_path(), self.pending_path());
        format!("#!/bin/sh\n# undoes what the panel changed, unless the change was confirmed\n{undo}\nrm -f {previous} {pending}\n")
    }

    /// Where `arm` keeps what was there before, for an undo that reads it.
    pub fn kept(&self) -> String {
        self.previous_path()
    }

    /// A change of a file has its way back in `script`; one of commands has only what was written when it was armed.
    fn way_back(&self) -> String {
        if self.file.is_empty() { format!(". {}", self.script_path()) } else { self.script() }
    }

    fn boot_unit(&self) -> String {
        format!(
            "[Unit]\n\
             Description=Undo a {name} change the panel left unconfirmed\n\
             ConditionPathExists={pending}\n\
             {order}={service}.service\n\n\
             [Service]\nType=oneshot\nExecStart=/bin/sh {script}\n\n\
             [Install]\nWantedBy=multi-user.target\n",
            name = self.name,
            pending = self.pending_path(),
            service = self.service,
            order = self.order,
            script = self.script_path(),
        )
    }

    pub fn is_pending(&self) -> bool {
        exists(&self.pending_path())
    }

    /// Seconds left to confirm, negative when the time is over.
    pub fn left(&self) -> Option<i64> {
        rd(self.pending_path())?.parse::<f64>().ok().map(|until| (until - now()) as i64)
    }

    /// Call after the file has been changed and checked, before the service
    /// rereads it: the way back has to be armed first.
    pub fn arm(&self, previous: Option<&str>) -> R<()> {
        self.arm_with(previous, &self.script())
    }

    /// The way back given as shell commands: they must not contain anything secret or unchecked.
    pub fn arm_commands(&self, previous: Option<&str>, undo: &str) -> R<()> {
        self.arm_with(previous, &self.script_of(undo))
    }

    fn arm_with(&self, previous: Option<&str>, script: &str) -> R<()> {
        std::fs::create_dir_all(STATE).map_err(|e| e.to_string())?;
        put(&self.previous_path(), previous)?;
        private_write(&self.pending_path(), format!("{}\n", now() as u64 + SECONDS).as_bytes())?;
        let _ = run(&["systemctl", "stop", &format!("{}.timer", self.timer)], 30);
        let _ = run(&["systemctl", "reset-failed", &format!("{}.service", self.timer)], 30);
        private_write(&self.script_path(), script.as_bytes())?;
        private_write(&format!("/etc/systemd/system/{}", self.boot), self.boot_unit().as_bytes())?;
        check(&["systemctl", "daemon-reload"], 60)?;
        check(&["systemctl", "enable", self.boot], 60)?;
        check(
            &[
                "systemd-run",
                &format!("--unit={}", self.timer),
                "--collect",
                &format!("--on-active={SECONDS}s"),
                "--timer-property=AccuracySec=1s",
                "/bin/sh",
                &self.script_path(),
            ],
            60,
        )?;
        Ok(())
    }

    /// Forget the pending change after it failed to apply.
    pub fn abandon(&self) {
        // the timer first: it would still run, find no kept copy and delete the file. It may
        // not exist, when arming failed early.
        let _ = run(&["systemctl", "stop", &format!("{}.timer", self.timer)], 30);
        let _ = put(&self.pending_path(), None);
        let _ = put(&self.previous_path(), None);
    }

    pub fn confirm(&self) -> R<()> {
        if !self.is_pending() {
            return Err("too late: the previous settings are already back".into());
        }
        check(&["systemctl", "stop", &format!("{}.timer", self.timer)], 60)?;
        self.abandon();
        Ok(())
    }

    pub fn revert(&self) -> R<()> {
        if self.is_pending() {
            let _ = run(&["systemctl", "stop", &format!("{}.timer", self.timer)], 30);
            check(&["/bin/sh", "-c", &self.way_back()], 60)?;
        }
        Ok(())
    }

    /// The timer was lost, for example by a reboot: undo now.
    pub fn catch_up(&self) -> Option<u64> {
        match self.left() {
            Some(left) if left < -10 => {
                let _ = run(&["/bin/sh", "-c", &self.way_back()], 60);
                None
            }
            Some(left) => Some(left.max(0) as u64),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_back_never_waits_for_the_service() {
        let change = Change { name: "sshd", file: "/x", service: "sshd", order: "Before", timer: "t", boot: "b.service" };
        assert!(change.script().contains("systemctl --no-block try-reload-or-restart sshd"));
        assert!(change.boot_unit().contains("Before=sshd.service"));
    }

    #[test]
    fn a_way_back_of_commands_cleans_up_after_itself() {
        let change = Change { name: "mobile", file: "", service: "NetworkManager", order: "After", timer: "t", boot: "b.service" };
        let script = change.script_of("nmcli radio wwan on");
        assert!(script.contains("\nnmcli radio wwan on\nrm -f /var/lib/phone-panel/mobile-previous /var/lib/phone-panel/mobile-pending\n"));
        // nothing but what was given: NetworkManager is never reloaded, the Wi-Fi hangs on it
        assert!(!script.contains("systemctl"));
        assert_eq!(change.way_back(), ". /var/lib/phone-panel/mobile-revert.sh");
    }
}
