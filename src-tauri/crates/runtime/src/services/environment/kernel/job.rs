use super::types::TrimMemoryReport;
use crate::app::{Result, RuntimeError};
#[cfg(target_os = "windows")]
use std::collections::HashMap;
#[cfg(target_os = "windows")]
use std::sync::Arc;
#[cfg(target_os = "windows")]
use tokio::sync::RwLock;

#[cfg(target_os = "windows")]
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    },
    System::Memory::SetProcessWorkingSetSizeEx,
    System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
    System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, WaitForSingleObject,
    },
};

#[cfg(target_os = "windows")]
pub struct JobHandle {
    handle: HANDLE,
    process: std::sync::Mutex<Option<HANDLE>>,
}

#[cfg(target_os = "windows")]
impl JobHandle {
    pub fn create() -> Result<Self> {
        unsafe {
            let handle = CreateJobObjectW(None, None).map_err(|error| {
                RuntimeError::Internal(format!("Failed to create job object: {}", error))
            })?;

            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|error| {
                RuntimeError::Internal(format!("Failed to set job object information: {}", error))
            })?;

            Ok(Self { handle, process: std::sync::Mutex::new(None) })
        }
    }

    pub fn assign_process(&self, pid: u32) -> Result<()> {
        unsafe {
            let process_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid)
                .map_err(|error| {
                    RuntimeError::Internal(format!("Failed to open process {}: {}", pid, error))
                })?;

            if let Err(error) = AssignProcessToJobObject(self.handle, process_handle) {
                let _ = CloseHandle(process_handle);
                return Err(RuntimeError::Internal(format!("Failed to assign process to job: {error}")));
            }
            *self.process.lock().expect("process handle lock") = Some(process_handle);
            Ok(())
        }
    }

    async fn wait_for_exit(self: &Arc<Self>, timeout: std::time::Duration) -> bool {
        let job = self.clone();
        tokio::task::spawn_blocking(move || {
            let process = *job.process.lock().expect("process handle lock");
            process.is_some_and(|process| unsafe { WaitForSingleObject(process, timeout.as_millis().min(u32::MAX as u128) as u32) == WAIT_OBJECT_0 })
        }).await.unwrap_or(false)
    }

    fn terminate(&self) -> Result<()> {
        unsafe { TerminateJobObject(self.handle, 1) }.map_err(|error| RuntimeError::Internal(format!("Cannot terminate owned browser job: {error}")))
    }

    /// 列出 Job 内所有存活进程 PID 并裁剪其工作集（释放非活跃物理内存页）。
    fn trim_working_set(&self) -> (usize, u64) {
        const MAX_PIDS: usize = 512;
        let header_size = std::mem::size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
        let total_size = header_size + MAX_PIDS * std::mem::size_of::<usize>();
        let mut buffer = vec![0u8; total_size];

        let ok = unsafe {
            QueryInformationJobObject(
                Some(self.handle),
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr() as *mut _,
                buffer.len() as u32,
                None,
            )
            .is_ok()
        };
        if !ok {
            return (0, 0);
        }

        let list_ptr = buffer.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST;
        let count = unsafe { (*list_ptr).NumberOfProcessIdsInList as usize }.min(MAX_PIDS);
        let pids_ptr = unsafe { (*list_ptr).ProcessIdList.as_ptr() };
        let pids = unsafe { std::slice::from_raw_parts(pids_ptr, count) };

        let mut trimmed_count = 0usize;
        let mut reclaimed_bytes = 0u64;

        for &pid_raw in pids {
            let pid = pid_raw as u32;
            if pid == 0 {
                continue;
            }
            unsafe {
                let Ok(handle) = OpenProcess(
                    PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION,
                    false,
                    pid,
                ) else {
                    continue;
                };
                let before = process_working_set_bytes(handle);
                let trimmed = SetProcessWorkingSetSizeEx(
                    handle,
                    usize::MAX,
                    usize::MAX,
                    windows::Win32::System::Memory::SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
                )
                .is_ok();
                if trimmed {
                    trimmed_count += 1;
                    let after = process_working_set_bytes(handle);
                    reclaimed_bytes = reclaimed_bytes.saturating_add(before.saturating_sub(after));
                }
                let _ = CloseHandle(handle);
            }
        }

        (trimmed_count, reclaimed_bytes)
    }
}

#[cfg(target_os = "windows")]
unsafe fn process_working_set_bytes(handle: HANDLE) -> u64 {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe {
        GetProcessMemoryInfo(handle, &mut counters, counters.cb).is_ok()
    };
    if ok { counters.WorkingSetSize as u64 } else { 0 }
}

#[cfg(target_os = "windows")]
impl Drop for JobHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
            if let Some(process) = self.process.get_mut().ok().and_then(Option::take) { let _ = CloseHandle(process); }
        }
    }
}

#[cfg(target_os = "windows")]
unsafe impl Send for JobHandle {}
#[cfg(target_os = "windows")]
unsafe impl Sync for JobHandle {}

pub struct JobManager {
    #[cfg(target_os = "windows")]
    jobs: Arc<RwLock<HashMap<String, Arc<JobHandle>>>>,
}

impl JobManager {
    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            jobs: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    #[cfg(target_os = "windows")]
    pub async fn create_and_assign(&self, env_uuid: &str, pid: u32) -> Result<()> {
        let job = JobHandle::create()?;
        job.assign_process(pid)?;

        let mut jobs = self.jobs.write().await;
        jobs.insert(env_uuid.to_string(), Arc::new(job));
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    pub async fn create_and_assign(&self, _env_uuid: &str, _pid: u32) -> Result<()> {
        Ok(())
    }

    #[cfg(target_os = "windows")]
    pub async fn remove(&self, env_uuid: &str) {
        let mut jobs = self.jobs.write().await;
        jobs.remove(env_uuid);
    }

    /// Retain the job until the browser has really exited, allowing Chromium to
    /// flush its profile. The held process handle avoids PID-reuse races.
    #[cfg(target_os = "windows")]
    pub async fn finish_process(&self, env_uuid: &str) -> Result<Option<bool>> {
        // Chromium 关闭时最多等 10 秒让网络服务进程写完 Cookie/缓存并退出
        // （BrowserProcessIOThread::ProcessHostCleanUp）。宽限要比它长，浏览器才能自己走完退出流程，
        // 不在它放弃等待之前被强杀
        self.finish_process_with_timeout(env_uuid, std::time::Duration::from_secs(15)).await
    }

    #[cfg(target_os = "windows")]
    async fn finish_process_with_timeout(&self, env_uuid: &str, grace: std::time::Duration) -> Result<Option<bool>> {
        let job = self.jobs.read().await.get(env_uuid).cloned();
        let Some(job) = job else { return Ok(None) };
        let forced = !job.wait_for_exit(grace).await;
        if forced {
            job.terminate()?;
            // 强制结束后进程退出也可能被机器负载拖慢（编译、杀毒）：3 秒、15 秒都实测过误报失败
            // （满负载编译时强杀后约 17 秒才退出）。进程已经在被结束，这里只是多等一会儿
            if !job.wait_for_exit(std::time::Duration::from_secs(30)).await {
                return Err(RuntimeError::Internal("Owned browser did not exit after termination".into()));
            }
        }
        let mut jobs = self.jobs.write().await;
        if jobs.get(env_uuid).is_some_and(|current| Arc::ptr_eq(current, &job)) {
            jobs.remove(env_uuid);
            Ok(Some(forced))
        } else { Ok(None) }
    }

    /// 裁剪指定环境（或全部受管环境）的浏览器进程工作集内存。
    #[cfg(target_os = "windows")]
    pub async fn trim_working_set(&self, env_uuid: Option<&str>) -> TrimMemoryReport {
        let targets: Vec<Arc<JobHandle>> = {
            let jobs = self.jobs.read().await;
            match env_uuid {
                Some(id) => jobs.get(id).cloned().into_iter().collect(),
                None => jobs.values().cloned().collect(),
            }
        };

        if targets.is_empty() {
            return TrimMemoryReport::default();
        }

        tokio::task::spawn_blocking(move || {
            let mut report = TrimMemoryReport::default();
            for job in targets {
                let (procs, bytes) = job.trim_working_set();
                if procs > 0 {
                    report.environments_trimmed += 1;
                    report.processes_trimmed += procs;
                    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
                }
            }
            report
        })
        .await
        .unwrap_or_default()
    }

    #[cfg(not(target_os = "windows"))]
    pub async fn trim_working_set(&self, _env_uuid: Option<&str>) -> TrimMemoryReport {
        TrimMemoryReport::default()
    }

    #[cfg(not(target_os = "windows"))]
    pub async fn remove(&self, _env_uuid: &str) {}

    #[cfg(target_os = "windows")]
    pub async fn clear_all(&self) {
        let mut jobs = self.jobs.write().await;
        jobs.clear();
    }

    #[cfg(not(target_os = "windows"))]
    pub async fn clear_all(&self) {}
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    fn child(script: &str) -> std::process::Child {
        let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        Command::new(shell).args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(0x08000000).spawn().unwrap()
    }

    #[tokio::test]
    async fn graceful_stop_retains_the_job_until_owned_process_flushes_and_exits() {
        let file = std::env::temp_dir().join(format!("mz-flush-{}", rand::random::<u64>()));
        let script = format!("Start-Sleep -Milliseconds 200; Set-Content -LiteralPath '{}' -Value flushed", file.to_string_lossy().replace('\'', "''"));
        let mut child = child(&script);
        let manager = JobManager::new();
        manager.create_and_assign("test-owned", child.id()).await.unwrap();
        let result = manager.finish_process("test-owned").await;
        let _ = child.kill(); let _ = child.wait();
        assert_eq!(result.unwrap(), Some(false));
        assert!(std::fs::read_to_string(&file).unwrap().contains("flushed"));
        std::fs::remove_file(file).unwrap();
    }

    #[tokio::test]
    async fn timeout_terminates_only_the_owned_job_and_reports_forced_shutdown() {
        let mut child = child("Start-Sleep -Seconds 30");
        let manager = JobManager::new();
        manager.create_and_assign("test-owned", child.id()).await.unwrap();
        let result = manager.finish_process_with_timeout("test-owned", std::time::Duration::from_millis(10)).await;
        let _ = child.kill(); let _ = child.wait();
        assert_eq!(result.unwrap(), Some(true));
        assert!(manager.jobs.read().await.is_empty());
    }

    #[tokio::test]
    async fn trim_working_set_returns_zero_when_empty() {
        let manager = JobManager::new();
        let report = manager.trim_working_set(None).await;
        assert_eq!(report.environments_trimmed, 0);
        assert_eq!(report.processes_trimmed, 0);
        assert_eq!(report.reclaimed_bytes, 0);
    }
}

impl Default for JobManager {
    fn default() -> Self {
        Self::new()
    }
}
