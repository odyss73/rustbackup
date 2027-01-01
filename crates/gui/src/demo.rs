//! Invented data for `rustbackup --demo`: work on the interface without a service.

use chrono::{Duration, Local};
use rustbackup_core::config::{Nas, Settings};
use rustbackup_core::proto::*;

pub fn status() -> Status {
    let now = Local::now();
    let (total, done) = (812_000_000_000u64, 301_500_000_000u64);
    let speed = 74.0e6;
    Status {
        version: rustbackup_core::VERSION.into(),
        phase: Phase::Running,
        job: Some(Job {
            kind: JobKind::Files,
            started: now - Duration::minutes(68),
            progress: Progress {
                percent: Some(done as f64 / total as f64 * 100.0),
                files_done: 418_220,
                files_total: 1_204_551,
                bytes_done: done,
                bytes_total: total,
                bytes_per_second: speed,
                eta_seconds: Some(((total - done) as f64 / speed) as u64),
                io_read: Some(618_000_000_000),
                io_read_per_second: 131.0e6,
                current: vec!["/C/Users/demo/Videos/holiday.mp4".into(), "/C/Users/demo/Documents/report.docx".into()],
                disk_priority: Some(2),
                ..Default::default()
            },
        }),
        history: History {
            files_ok: Some(now - Duration::hours(21)),
            image_ok: Some(now - Duration::days(3)),
            maintenance_ok: Some(now - Duration::days(3)),
            ..Default::default()
        },
        next_run: Some(now - Duration::hours(1)),
        nas_online: Some(true),
        route: Some("Tailscale".into()),
        storage_free: Some(8_796_000_000_000),
        storage_total: Some(16_162_000_000_000),
        on_ac_power: Some(true),
        keep_display_on: false,
        password_set: true,
    }
}

pub fn reply(r: &Request) -> Response {
    let gb = 1_000_000_000;
    match r {
        Request::Drives => {
            let d = |root: &str, label: &str, fs: &str, total, free, included| Drive {
                root: root.into(),
                label: label.into(),
                file_system: fs.into(),
                total,
                free,
                included,
                backed_up: included && root == "C:\\",
            };
            Response::Drives(vec![
                d("C:\\", "Windows", "NTFS", 1000 * gb, 240 * gb, true),
                d("D:\\", "Data", "NTFS", 500 * gb, 448 * gb, true),
                d("E:\\", "", "", 0, 0, false),
            ])
        }
        Request::Snapshots => Response::Snapshots(
            (0..6)
                .map(|i| Snapshot {
                    id: format!("{:08x}", 0x5f3a_91c2u32.wrapping_mul(i + 3)),
                    time: (Local::now() - Duration::hours(21 + 24 * i64::from(i))).fixed_offset(),
                    hostname: "DEMO-PC".into(),
                    paths: vec!["C:\\".into(), "D:\\".into()],
                    tags: vec![if i == 3 { "system" } else { "laptop" }.into()],
                    summary: Some(SnapshotSummary {
                        total_bytes_processed: if i == 3 { 96 * gb } else { 811 * gb },
                        data_added: 2 * gb + u64::from(i) * 310_000_000,
                        ..Default::default()
                    }),
                })
                .collect(),
        ),
        Request::Settings => Response::Settings(Some(Box::new(Settings {
            repository: "restic".into(),
            nas: Some(Nas {
                host: "192.0.2.10".into(),
                share: "Backup".into(),
                user: "backup".into(),
                mac: Some("00-00-5E-00-53-01".into()),
                ..Default::default()
            }),
            sources: vec!["C:\\".into(), "D:\\".into()],
            system_image: true,
            ..Default::default()
        }))),
        Request::Log { .. } => Response::Log(vec!["2026-01-01 12:00:00  File backup started".into()]),
        _ => Response::Ok,
    }
}
