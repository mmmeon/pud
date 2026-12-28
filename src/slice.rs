//! The systemd user slice that all sessions pud starts on a machine share, so that they, their subagents and
//! the suites they run cannot take the machine down. A slice needs no unit file: naming it makes it, and
//! `set-property --runtime` limits it until the next boot. Each session is a scope in it; the tmux server is not.
//!
//! `pud run`'s scopes (`jail`) are outside it, each with a cap of its own.

use crate::config::Machine;
use crate::probe::Probe;

pub const SLICE: &str = "pud.slice";

/// What the sessions may use together. 0 is no limit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limits {
    /// In percent of one core, as `CPUQuota=` takes it.
    pub cpu: u32,
    pub mem_mb: u64,
}

/// `sessions_cores` and `sessions_mem_gb`, else five sixths of the cores, and the memory less a quarter, or
/// less 8 GiB where a quarter is more: what is left is for the desktop, the tmux server and `pud run`.
pub fn limits(m: &Machine, p: &Probe) -> Limits {
    let total = p.mem_total_kb >> 10;
    Limits {
        cpu: m.sessions_cores.map_or(p.cores.saturating_mul(500) / 6, |n| n.saturating_mul(100)),
        mem_mb: m.sessions_mem_gb.map_or(total - (total / 4).min(8 << 10), |g| u64::from(g) << 10),
    }
}

impl Limits {
    /// All of them each time, so that a start also takes away what an earlier one set.
    ///
    /// No `MemoryHigh`: agents' memory is hardly reclaimable, so over it all sessions would stand still and
    /// none would end. At `MemoryMax` the kernel kills one process, the largest as a rule. Some swap is allowed, for
    /// sessions that sit idle, but not enough to thrash for long.
    fn properties(&self) -> String {
        let cpu = if self.cpu == 0 { "CPUWeight= CPUQuota=".to_string() } else { format!("CPUWeight=50 CPUQuota={}%", self.cpu) };
        match self.mem_mb {
            0 => format!("{cpu} MemoryMax=infinity MemorySwapMax=infinity"),
            mb => format!("{cpu} MemoryMax={mb}M MemorySwapMax={}M", mb / 4),
        }
    }
}

/// Shell function `sc <slice>`: tries whether a scope can be made in that slice, and sets `$o` to the options for
/// it, or `$e` to why not. `OOMPolicy=continue` keeps systemd from ending a whole session when one of its processes was
/// killed; before 253 scopes neither have it nor do that. The description would else be the whole command, brief
/// included, and go to the journal. A tmux server may lack `XDG_RUNTIME_DIR`, which leads to the user's systemd.
pub const SCOPE: &str = r#"sc() {
  [ -n "$XDG_RUNTIME_DIR" ] || [ ! -d "/run/user/$(id -u)" ] || export XDG_RUNTIME_DIR="/run/user/$(id -u)"
  for o in "-p OOMPolicy=continue" ""; do
    e=$(systemd-run --user --scope -q --slice="$1" $o true 2>&1) || continue
    systemd-run --help 2>/dev/null | grep -q -e --expand-environment && o="$o --expand-environment=no"
    o="--user --scope -q --slice=$1 --description=pud $o"
    return 0
  done
  return 1
}
"#;

/// For the start script: sets `$sl` to the slice for the session, limited, or to nothing with a `warn=` line; and
/// `nt`, which is `tmux new-session`. That starts the server when none runs, in the cgroup of its caller, so when pud is called
/// from a session in the slice `nt` runs it in a scope outside.
pub fn setup(limits: Option<&Limits>) -> String {
    let mut s = format!("{SCOPE}sl=\n");
    if let Some(l) = limits.filter(|l| **l != Limits::default()) {
        s += &format!(
            "if sc {SLICE} && e=$(systemctl --user set-property --runtime {SLICE} {} 2>&1); then sl={SLICE}\n\
             else printf 'warn=the session starts without a CPU or memory limit, as the systemd of the user there does not do it: %s\\n' \"$(printf '%s\\n' \"$e\" | tr -d '\\r' | head -n 1)\"; fi\n",
            l.properties()
        );
    }
    s + "nt() { tmux new-session \"$@\"; }\n\
         if grep -q '/pud\\.slice/' /proc/self/cgroup 2>/dev/null && sc app.slice; then to=$o; nt() { systemd-run $to -- tmux new-session \"$@\"; }; fi\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(keys: &str, cores: u32, gb: u64) -> Limits {
        let c = crate::config::parse(&format!("[[machine]]\nname = \"a\"\n{keys}")).unwrap();
        let said = "os=Linux\narch=x86_64\nload=0\ncores=1\nmem_total_kb=1\nmem_avail_kb=1\nsessions=0\npud_sessions=0\nclaude=1\ntmux=1\n";
        limits(&c.machines[0], &Probe { cores, mem_total_kb: gb << 20, ..crate::probe::parse(said).unwrap() })
    }

    #[test]
    fn the_defaults_leave_room_on_small_and_large_machines() {
        let l = |cpu, mem_mb| Limits { cpu, mem_mb };
        assert_eq!(of("", 12, 14), l(1000, 10752));
        assert_eq!(of("", 16, 32), l(1333, 24 << 10));
        assert_eq!(of("", 32, 64), l(2666, 56 << 10));
        assert_eq!(of("", 1, 2), l(83, 1536));
        assert_eq!(of("", 0, 0), Limits::default(), "a machine that does not say is not limited");
    }

    #[test]
    fn the_settings_change_each_limit_or_switch_it_off() {
        assert_eq!(of("sessions_mem_gb = 6\nsessions_cores = 4\n", 12, 14), Limits { cpu: 400, mem_mb: 6 << 10 });
        assert_eq!(of("sessions_mem_gb = 0\n", 12, 14).properties(), "CPUWeight=50 CPUQuota=1000% MemoryMax=infinity MemorySwapMax=infinity");
        assert_eq!(of("sessions_cores = 0\n", 12, 14).properties(), "CPUWeight= CPUQuota= MemoryMax=10752M MemorySwapMax=2688M");
        let off = of("sessions_mem_gb = 0\nsessions_cores = 0\n", 12, 14);
        assert!(!setup(Some(&off)).contains("set-property") && setup(Some(&off)) == setup(None));
        assert!(crate::config::parse("[[machine]]\nname = \"a\"\nsessions_cores = \"4\"\n").unwrap_err().contains("wrong type for sessions_cores"));
    }
}
