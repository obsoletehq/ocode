//! Adaptive subagent slot budget derived from CPU cores and available RAM.

use tokio::sync::Semaphore;

use ocode_config::Config;

pub fn compute_slots(config: &Config) -> u32 {
    let system = sysinfo::System::new_all().ok();
    let cpu_cores = system
        .as_ref()
        .map_or(1, |system| system.cpus().len().max(1));
    let available_ram_mb = system
        .as_ref()
        .map_or(0, |system| system.available_memory() / (1024 * 1024));
    slots_for(
        cpu_cores,
        available_ram_mb,
        config.subagents.ram_reserve_mb,
        config.subagents.max_parallel_cap,
    )
}

pub fn slots_for(
    cpu_cores: usize,
    available_ram_mb: u64,
    ram_reserve_mb: u64,
    max_cap: u32,
) -> u32 {
    let by_ram = available_ram_mb.saturating_sub(ram_reserve_mb) / 512;
    let slots = (cpu_cores as u64)
        .min(by_ram)
        .max(1)
        .min(u64::from(max_cap.max(1)));
    slots as u32
}

pub struct SubagentScheduler {
    semaphore: std::sync::Arc<Semaphore>,
    max_slots: u32,
}

impl SubagentScheduler {
    pub fn new(max_slots: u32) -> Self {
        let max_slots = max_slots.max(1);
        Self {
            semaphore: std::sync::Arc::new(Semaphore::new(max_slots as usize)),
            max_slots,
        }
    }

    pub fn max_slots(&self) -> u32 {
        self.max_slots
    }

    pub async fn acquire(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.semaphore
            .clone()
            .acquire_owned()
            .await
            .expect("subagent semaphore is never closed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_clamped_between_one_and_cap() {
        assert_eq!(slots_for(8, 16_384, 2048, 12), 8);
        assert_eq!(slots_for(32, 16_384, 2048, 12), 12);
        assert_eq!(slots_for(8, 1024, 2048, 12), 1);
        assert_eq!(slots_for(0, 0, 2048, 12), 1);
    }

    #[tokio::test]
    async fn scheduler_grants_and_releases_slots() {
        let scheduler = SubagentScheduler::new(2);
        assert_eq!(scheduler.max_slots(), 2);
        let first = scheduler.acquire().await;
        let second = scheduler.acquire().await;
        let third = tokio::time::timeout(std::time::Duration::from_millis(50), scheduler.acquire());
        assert!(third.await.is_err());
        drop(first);
        let third =
            tokio::time::timeout(std::time::Duration::from_millis(200), scheduler.acquire());
        assert!(third.await.is_ok());
        drop(second);
    }
}
