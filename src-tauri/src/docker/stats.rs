//! Docker stats 응답을 화면용 숫자로 바꾸는 순수 함수.

use bollard::models::ContainerStatsResponse;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TaskStats {
    /// 100 = CPU 1개를 다 쓰는 중
    pub cpu_percent: f64,
    pub memory_used_bytes: u64,
    pub memory_limit_bytes: u64,
    pub pids: u64,
}

pub fn summarize(s: &ContainerStatsResponse) -> TaskStats {
    TaskStats {
        cpu_percent: cpu_percent(s),
        memory_used_bytes: memory_used(s),
        memory_limit_bytes: s.memory_stats.as_ref().and_then(|m| m.limit).unwrap_or(0),
        pids: s.pids_stats.as_ref().and_then(|p| p.current).unwrap_or(0),
    }
}

/// `docker stats`와 같은 계산: (컨테이너 CPU 증가량 / 시스템 CPU 증가량) × CPU 수 × 100
pub fn cpu_percent(s: &ContainerStatsResponse) -> f64 {
    let (Some(cur), Some(pre)) = (s.cpu_stats.as_ref(), s.precpu_stats.as_ref()) else {
        return 0.0;
    };
    let total = |c: &bollard::models::ContainerCpuStats| c.cpu_usage.as_ref().and_then(|u| u.total_usage).unwrap_or(0);
    let cpu_delta = total(cur).saturating_sub(total(pre));
    let sys_delta = cur
        .system_cpu_usage
        .unwrap_or(0)
        .saturating_sub(pre.system_cpu_usage.unwrap_or(0));
    if cpu_delta == 0 || sys_delta == 0 {
        return 0.0;
    }
    let online = cur
        .online_cpus
        .map(u64::from)
        .or_else(|| cur.cpu_usage.as_ref().and_then(|u| u.percpu_usage.as_ref()).map(|v| v.len() as u64))
        .filter(|n| *n > 0)
        .unwrap_or(1);
    let pct = cpu_delta as f64 / sys_delta as f64 * online as f64 * 100.0;
    (pct * 10.0).round() / 10.0
}

/// 페이지 캐시를 뺀 실제 사용량 (cgroup v2: inactive_file, v1: total_inactive_file).
pub fn memory_used(s: &ContainerStatsResponse) -> u64 {
    let Some(m) = s.memory_stats.as_ref() else { return 0 };
    let usage = m.usage.unwrap_or(0);
    let cache = m
        .stats
        .as_ref()
        .and_then(|st| st.get("inactive_file").or_else(|| st.get("total_inactive_file")).copied())
        .unwrap_or(0);
    usage.saturating_sub(cache)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{ContainerCpuStats, ContainerCpuUsage, ContainerMemoryStats};
    use std::collections::HashMap;

    fn cpu(total: u64, system: u64, online: u32) -> ContainerCpuStats {
        ContainerCpuStats {
            cpu_usage: Some(ContainerCpuUsage { total_usage: Some(total), ..Default::default() }),
            system_cpu_usage: Some(system),
            online_cpus: Some(online),
            ..Default::default()
        }
    }

    #[test]
    fn computes_cpu_percent_like_docker_stats() {
        let s = ContainerStatsResponse {
            cpu_stats: Some(cpu(1_500, 20_000, 4)),
            precpu_stats: Some(cpu(1_000, 10_000, 4)),
            ..Default::default()
        };
        // 500 / 10000 * 4 * 100 = 20%
        assert_eq!(cpu_percent(&s), 20.0);
    }

    #[test]
    fn cpu_percent_is_zero_without_previous_sample() {
        let s = ContainerStatsResponse { cpu_stats: Some(cpu(1_500, 20_000, 4)), ..Default::default() };
        assert_eq!(cpu_percent(&s), 0.0);
    }

    #[test]
    fn memory_excludes_page_cache() {
        let s = ContainerStatsResponse {
            memory_stats: Some(ContainerMemoryStats {
                usage: Some(1000),
                limit: Some(4000),
                stats: Some(HashMap::from([("inactive_file".to_string(), 300u64)])),
                ..Default::default()
            }),
            ..Default::default()
        };
        let t = summarize(&s);
        assert_eq!(t.memory_used_bytes, 700);
        assert_eq!(t.memory_limit_bytes, 4000);
    }
}
