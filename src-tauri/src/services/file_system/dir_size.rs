use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_CONCURRENT_WORKERS: usize = 8;

/// Windows `FILE_ATTRIBUTE_REPARSE_POINT`，覆盖 symlink 与 NTFS Junction。
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

/// 并发统计多个目录的大小（字节），返回顺序与输入 `paths` 严格一致。
pub fn calculate_directory_sizes(paths: &[PathBuf]) -> Vec<u64> {
    if paths.is_empty() {
        return Vec::new();
    }
    if paths.len() == 1 {
        return vec![dir_size(&paths[0])];
    }

    let available = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let worker_count = paths.len().min(available).min(MAX_CONCURRENT_WORKERS).max(1);

    if worker_count == 1 {
        return paths.iter().map(|p| dir_size(p)).collect();
    }

    let mut results = vec![0u64; paths.len()];
    let next_index = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let next_ref = &next_index;
            handles.push(scope.spawn(move || {
                let mut local = Vec::new();
                loop {
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= paths.len() {
                        break;
                    }
                    local.push((idx, dir_size(&paths[idx])));
                }
                local
            }));
        }

        for handle in handles {
            if let Ok(entries) = handle.join() {
                for (idx, size) in entries {
                    results[idx] = size;
                }
            }
        }
    });

    results
}

/// 使用显式栈与 `DirEntry::metadata()` 迭代计算目录大小，避免深层递归栈溢出及额外系统调用。
fn dir_size(root: &Path) -> u64 {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return 0;
    };
    if !root_meta.is_dir() || is_reparse_point(&root_meta) {
        return 0;
    }

    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                // Windows 上部分 Junction 的 file_type().is_symlink() 可能为 false，通过属性二次确认
                if entry
                    .metadata()
                    .map(|meta| is_reparse_point(&meta))
                    .unwrap_or(false)
                {
                    continue;
                }
                stack.push(entry.path());
            } else if file_type.is_file() {
                // 优先使用 DirEntry::metadata()，在 Windows 上直接复用目录枚举缓存，无需额外系统调用
                if let Ok(meta) = entry.metadata() {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }

    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("mz_storage_test_{name}_{unique}"));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn calculates_nested_directories_empty_and_missing_paths() {
        let root = TempDir::new("nested");
        let dir_a = root.path().join("a");
        let dir_a_sub = dir_a.join("sub");
        let dir_empty = root.path().join("empty");
        let missing = root.path().join("does_not_exist");
        let single_file = root.path().join("top.bin");

        fs::create_dir_all(&dir_a_sub).unwrap();
        fs::create_dir_all(&dir_empty).unwrap();
        fs::write(dir_a.join("f1.txt"), vec![b'x'; 120]).unwrap();
        fs::write(dir_a_sub.join("f2.bin"), vec![b'y'; 380]).unwrap();
        fs::write(&single_file, vec![b'z'; 64]).unwrap();

        let sizes = calculate_directory_sizes(&[
            dir_a.clone(),
            dir_empty,
            missing,
            single_file,
        ]);

        assert_eq!(sizes, vec![500, 0, 0, 0]);
    }

    #[cfg(windows)]
    #[test]
    fn ignores_junctions_without_double_counting() {
        use std::process::Command;

        let root = TempDir::new("junction");
        let target_dir = root.path().join("target");
        let scan_dir = root.path().join("scan");
        fs::create_dir_all(&target_dir).unwrap();
        fs::create_dir_all(&scan_dir).unwrap();

        fs::write(target_dir.join("real.bin"), vec![b'a'; 256]).unwrap();
        fs::write(scan_dir.join("own.bin"), vec![b'b'; 100]).unwrap();

        let junction = scan_dir.join("junction_dir");
        let Ok(status) = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target_dir)
            .status()
        else {
            return;
        };
        if !status.success() {
            // 受限沙盒不允许创建 Junction 时跳过
            return;
        }

        let sizes = calculate_directory_sizes(&[scan_dir]);
        assert_eq!(sizes, vec![100]);
    }

    #[test]
    fn preserves_input_order_across_many_directories() {
        let root = TempDir::new("many_dirs");
        let mut paths = Vec::new();
        let mut expected = Vec::new();

        for i in 0..16u64 {
            let dir = root.path().join(format!("env_{i}"));
            let sub = dir.join("cache");
            fs::create_dir_all(&sub).unwrap();
            let size = (i + 1) * 137;
            fs::write(sub.join("data.bin"), vec![b'd'; size as usize]).unwrap();
            paths.push(dir);
            expected.push(size);
        }

        assert_eq!(calculate_directory_sizes(&paths), expected);
    }

    #[test]
    fn handles_empty_input_slice() {
        assert_eq!(calculate_directory_sizes(&[]), Vec::<u64>::new());
    }
}
