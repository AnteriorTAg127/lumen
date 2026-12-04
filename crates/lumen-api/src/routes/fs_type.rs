//! 数据目录落在哪种文件系统上：`flock` 的「一个数据目录只有一个宿主」在网络盘上会变弱。
//!
//! 背景（`crates/lumen-server/src/instance.rs`）：独占靠的是 `flock(LOCK_EX | LOCK_NB)` 钉在
//! `<data-dir>/lumen.lock` 上。NFS / CIFS 上这把锁的语义取决于服务端实现——**可能根本不互斥，
//! 也可能只在同一个挂载点内有效**。于是两个宿主都能拿到「锁」，各自以为自己独占着同一份数据，
//! 各记一套台账。代码里做不到拦截（内核替我们决定的语义改不了），能做的只有**说出来**：
//! 体检里加一项 `data.dir-fs`（见 `doctor.rs`），盘一换就提醒。
//!
//! 这里只做一件事：从 `/proc/self/mountinfo` 的文本里解析出「某个路径所在挂载点的 fstype」。
//!
//! - **为什么读 mountinfo 而不是 `statfs`**：`statfs` 要在每个 `target_os` 上各写一套
//!   `extern "C"` 与结构体（`statfs` / `statvfs` 的字段顺序还不一样），而这里只要一个名字；
//!   文本解析可以做成纯函数，喂字符串就能测，不碰文件系统。
//! - **为什么用 mountinfo 而不是 `/proc/mounts`**：mountinfo 的字段位置是规范钉死的
//!   （第 5 个字段是挂载点、`-` 之后第一个字段是 fstype），并且挂载点字段带 `\040` 这类转义
//!   ——路径里有空格时不会把挂载点认错。`mounts` 只有六个字段，挂载点与 fstype 混在靠前的
//!   位置上，还得靠「第 2 个字段」去猜。
//!
//! 判定「网络盘」的名单见 [`is_network_fs`]。名单宁可宽一点：这一项最高的等级只是 `warn`
//! （数据目录放网络盘仍然能用），漏报才是真的坑。

use std::path::Path;

/// 从 Linux 的 `/proc/self/mountinfo` 文本里找出 `path` 所在挂载点的 fstype。
///
/// 为什么用 mountinfo 而不是 `/proc/mounts`：前者带挂载点转义（`\040` 等），
/// 路径里有空格时不至于把挂载点认错。
///
/// 规则：
/// - **最长前缀匹配**：`/` 与 `/data` 都在表里时，`/data/x` 命 `/data`；
/// - 前缀按**路径分量**比（`Path::starts_with`），所以 `/database` 不算 `/data` 之下；
/// - 挂载点字段先解转义（`\040` 空格 / `\011` tab / `\012` 换行 / `\134` 反斜杠，以及任何
///   三位八进制转义）；
/// - 字段位置按 mountinfo 的格式：第 5 个字段（下标 4）是挂载点，`-` 之后第一个字段是 fstype；
/// - 垃圾行（字段不够、没有 `-`、`-` 出现在固定段里、挂载点不是绝对路径、fstype 为空）
///   一律跳过，不 panic；
/// - 一条都匹配不上时返回 `None`（调用方把它当作「不知道」，不是「本地盘」）。
pub fn fstype_for_path(mountinfo: &str, path: &Path) -> Option<String> {
    let mut best: Option<(usize, String)> = None;

    for line in mountinfo.lines() {
        // mountinfo 用单个空格分隔字段，且挂载点里的空格已经被转义成 `\040`，
        // 所以按空格切一定不会切坏挂载点。
        let fields: Vec<&str> = line.split(' ').collect();
        // 固定段就有 6 个字段（id / parent / major:minor / root / mount point / options），
        // 再加 `-`、fstype、source、super options。
        if fields.len() < 7 {
            continue;
        }
        let Some(dash) = fields.iter().position(|field| *field == "-") else {
            continue;
        };
        // `-` 之前的 6 个字段是固定段，所以分隔符最早就落在下标 6 上。
        if dash < 6 || dash + 1 >= fields.len() {
            continue;
        }

        let fstype = fields[dash + 1];
        if fstype.is_empty() {
            continue;
        }

        let mount_point = unescape_mount_field(fields[4]);
        // 用「`/` 分隔的字符串」比较，而不是 `Path::starts_with`：mountinfo 里的路径永远
        // 是 `/` 分隔且没有盘符，而 `Path` 的绝对性与分隔符跟随平台——同一份单测在
        // windows-latest 上跑时 `/data` 不算绝对路径，整项会直接返回 None（CI 上真踩到过）。
        if !mount_point.starts_with('/') {
            continue;
        }
        let mount_norm = normalize_path(&mount_point);
        let target = normalize_path(&path.to_string_lossy());
        if !is_under(&target, &mount_norm) {
            continue;
        }

        // 根挂载点深度是 0，否则就是分隔符个数（`/data` = 1、`/mnt/data` = 2）。
        // 直接数分隔符会把 `/` 也算成 1，与 `/data` 打平后根就抢走了更具体的那条。
        let depth = if mount_norm == "/" {
            0
        } else {
            mount_norm.matches('/').count()
        };
        // 只认更深的那个：`/` 与 `/data` 并存时，`/data/x` 必须命 `/data`。
        match &best {
            Some((best_depth, _)) if *best_depth >= depth => {}
            _ => best = Some((depth, fstype.to_string())),
        }
    }

    best.map(|(_, fstype)| fstype)
}

/// 把路径归一成「`/` 分隔、无重复分隔符、无尾随分隔符」的形式（根保持 `/`）。
fn normalize_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.replace('\\', "/").chars() {
        if ch == '/' {
            if !out.ends_with('/') {
                out.push('/');
            }
        } else {
            out.push(ch);
        }
    }
    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

/// `target` 是否落在 `mount` 之下（按路径分量，`/database` 不算 `/data` 之下）。
fn is_under(target: &str, mount: &str) -> bool {
    if mount == "/" {
        return target.starts_with('/');
    }
    target == mount || target.starts_with(&format!("{mount}/"))
}

/// 这个 fstype 是不是「`flock` 不一定互斥」的网络文件系统。
///
/// 名单：`nfs` / `nfs4` / `cifs` / `smb3` / `smbfs` / `9p` / `fuse.sshfs`，外加任何
/// `fuse.*`（rclone、s3fs、davfs、gcsfuse…）。FUSE 的锁由用户态守护进程转发，转给谁、
/// 跨不跨机，体检没法知道；这些文件系统上放数据目录的人，本来也是奔着「远程」去的。
///
/// 名字大小写与首尾空白都不计较（mountinfo 里通常是小写）。
pub fn is_network_fs(fstype: &str) -> bool {
    let name = fstype.trim().to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    if matches!(
        name.as_str(),
        "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "fuse.sshfs"
    ) {
        return true;
    }
    // 其余 `fuse.*` 按同一档处理：说一声比漏报好，最高也只是 `warn`。
    name.starts_with("fuse.")
}

/// 解 mountinfo 字段里的八进制转义：`\040` 空格、`\011` tab、`\012` 换行、`\134` 反斜杠。
///
/// 不合法（`\` 后面不是三位八进制、或者被截断在行尾）时原样保留那个反斜杠——宁可显示得
/// 难看一点，也不要把挂载点改成一个不存在的路径。
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &bytes[index + 1..index + 4];
            if digits.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
                let value = digits
                    .iter()
                    .fold(0u16, |acc, byte| acc * 8 + u16::from(byte - b'0'));
                if value <= 0o377 {
                    out.push(value as u8);
                    index += 4;
                    continue;
                }
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{fstype_for_path, is_network_fs};
    use std::path::Path;

    /// 一行 mountinfo：`id parent major:minor root mountPoint options - fstype source superOptions`。
    fn line(mount_point: &str, fstype: &str) -> String {
        format!("36 35 98:0 / {mount_point} rw,noatime - {fstype} /dev/root rw")
    }

    #[test]
    fn longest_prefix_wins_between_root_and_data() {
        let table = format!("{}\n{}", line("/", "ext4"), line("/data", "nfs4"));
        assert_eq!(
            fstype_for_path(&table, Path::new("/data/x")),
            Some("nfs4".to_string()),
            "`/data/x` 在 `/data` 上，不该被 `/` 那条抢走"
        );
        assert_eq!(
            fstype_for_path(&table, Path::new("/etc/lumen")),
            Some("ext4".to_string()),
            "只有 `/` 前缀时回落到根挂载点"
        );
    }

    #[test]
    fn mount_point_escapes_are_decoded() {
        // 空格 \040、tab \011、反斜杠 \134：三个都要能解，不然挂载点会认错。
        let table = [
            line("/mnt/my\\040data", "cifs"),
            line("/mnt/tab\\011dir", "xfs"),
            line("/mnt/back\\134slash", "btrfs"),
        ]
        .join("\n");
        assert_eq!(
            fstype_for_path(&table, Path::new("/mnt/my data/x")),
            Some("cifs".to_string())
        );
        assert_eq!(
            fstype_for_path(&table, Path::new("/mnt/tab\tdir/y")),
            Some("xfs".to_string())
        );
        assert_eq!(
            fstype_for_path(&table, Path::new("/mnt/back\\slash/z")),
            Some("btrfs".to_string()),
            "`\\134` 解码后是一个反斜杠"
        );
    }

    #[test]
    fn no_matching_mount_point_returns_none() {
        let table = line("/data", "ext4");
        assert_eq!(fstype_for_path(&table, Path::new("/elsewhere/x")), None);
        // 分量级前缀：`/database` 不在 `/data` 之下。
        assert_eq!(fstype_for_path(&table, Path::new("/database/x")), None);
        // 相对路径没有对应的挂载点（mountinfo 里全是绝对路径）。
        assert_eq!(fstype_for_path(&table, Path::new("data/x")), None);
    }

    #[test]
    fn garbage_lines_are_skipped_without_panic() {
        let table = [
            String::new(),
            "36 35 98:0 /".to_string(),
            "36 35 98:0 / /data rw,noatime".to_string(),
            "36 35 98:0 / /data rw - ".to_string(),
            // `-` 出现在固定段里：整行当垃圾，不能把 options 当 fstype。
            "36 35 - / /data rw,noatime - ext4 /dev/root rw".to_string(),
            // 挂载点不是绝对路径。
            "36 35 98:0 / data rw,noatime - ext4 /dev/root rw".to_string(),
        ]
        .join("\n");
        assert_eq!(fstype_for_path(&table, Path::new("/data/x")), None);

        // 同一个文本里混一行合法的，照样能解析出来（垃圾行只跳过，不污染结果）。
        let mixed = format!("{table}\n{}", line("/data", "xfs"));
        assert_eq!(
            fstype_for_path(&mixed, Path::new("/data/x")),
            Some("xfs".to_string())
        );
    }

    #[test]
    fn nfs4_is_network() {
        let table = line("/srv/lumen", "nfs4");
        let fstype = fstype_for_path(&table, Path::new("/srv/lumen/db")).unwrap();
        assert_eq!(fstype, "nfs4");
        assert!(is_network_fs(&fstype));
    }

    #[test]
    fn cifs_is_network() {
        let table = line("/mnt/share", "cifs");
        let fstype = fstype_for_path(&table, Path::new("/mnt/share/lumen")).unwrap();
        assert_eq!(fstype, "cifs");
        assert!(is_network_fs(&fstype));
    }

    #[test]
    fn fuse_sshfs_is_network() {
        let table = line("/home/me/remote", "fuse.sshfs");
        let fstype = fstype_for_path(&table, Path::new("/home/me/remote/lumen")).unwrap();
        assert_eq!(fstype, "fuse.sshfs");
        assert!(is_network_fs(&fstype));
        // 其它 `fuse.*` 也算：锁由守护进程转发，体检没法证明它跨机互斥。
        assert!(is_network_fs("fuse.rclone"));
    }

    #[test]
    fn local_filesystems_are_not_network() {
        for fstype in ["ext4", "xfs", "btrfs"] {
            assert!(!is_network_fs(fstype), "`{fstype}` 是本地盘，不该报网络盘");
        }
        // 边界：带空白的同一个名字（mountinfo 里不会出现，但别让判定反过来）。
        assert!(!is_network_fs(" ext4 "));
        assert!(!is_network_fs(""));
    }
}
