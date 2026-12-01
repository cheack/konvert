mod integrations;
mod stdin;

pub use integrations::handle_desktop_integrations;
pub use stdin::run_stdin_conversion;

use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

use crate::converter::{self, ConvertOptions};
use crate::history::{self, HistoryEntry, add_history_entry, format_bytes};
use crate::i18n::t;
use crate::notification::{JobProgressUpdate, Notifier};
use crate::process::{remove_pid_lock, write_pid_lock};

pub fn calculate_savings_str(orig: u64, out: u64) -> String {
    if orig > out && orig > 0 {
        let saved = orig - out;
        let pct = (saved as f64 / orig as f64) * 100.0;
        format!(
            "{} -> {} (-{:.0}%)",
            format_bytes(orig),
            format_bytes(out),
            pct
        )
    } else if out > orig && orig > 0 {
        let inc = out - orig;
        let pct = (inc as f64 / orig as f64) * 100.0;
        format!(
            "{} -> {} (+{:.0}%)",
            format_bytes(orig),
            format_bytes(out),
            pct
        )
    } else {
        format!("{} -> {}", format_bytes(orig), format_bytes(out))
    }
}

pub fn calculate_savings_pct(orig: u64, out: u64) -> f64 {
    if orig == 0 {
        return 0.0;
    }
    ((orig as f64 - out as f64) / orig as f64) * 100.0
}

enum WorkerProgressMsg<T> {
    Progress(i32, String),
    Done(Result<T>),
}

/// Waits for a background conversion/merge worker while forwarding genuine progress updates
/// or honest elapsed-time indeterminate ticks (never fabricating fake percentages) and
/// reflecting pause/resume state in desktop notifications.
fn wait_for_worker_with_progress<T>(
    rx: &std::sync::mpsc::Receiver<WorkerProgressMsg<T>>,
    notifier: &Notifier,
    progress_handle: &mut Option<crate::notification::ProgressSession>,
    headline: &str,
    source_value: &str,
    target_value: &str,
    batch_progress: Option<(u64, u64)>,
) -> Result<T> {
    let start_time = std::time::Instant::now();
    let mut progress_pct: Option<i32> = None;
    let mut last_detail = "...".to_string();
    let mut last_elapsed_sec: u64 = 0;
    let mut was_paused = false;

    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(WorkerProgressMsg::Done(res)) => return res,
            Ok(WorkerProgressMsg::Progress(pct, detail_text)) => {
                progress_pct = Some(pct);
                last_detail = detail_text.clone();
                if crate::process::is_job_paused() {
                    continue;
                }
                notifier.update_job(
                    progress_handle,
                    &JobProgressUpdate {
                        headline,
                        source_value,
                        target_value,
                        percent: Some(pct),
                        detail_text: Some(&detail_text),
                        batch_progress,
                    },
                );
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let is_paused = crate::process::is_job_paused();
                if is_paused {
                    if !was_paused {
                        was_paused = true;
                        let paused_text = format!("{} ({})", last_detail, t("notify_paused"));
                        notifier.update_job(
                            progress_handle,
                            &JobProgressUpdate {
                                headline,
                                source_value,
                                target_value,
                                percent: progress_pct,
                                detail_text: Some(&paused_text),
                                batch_progress,
                            },
                        );
                    }
                    continue;
                }
                if was_paused {
                    was_paused = false;
                    notifier.update_job(
                        progress_handle,
                        &JobProgressUpdate {
                            headline,
                            source_value,
                            target_value,
                            percent: progress_pct,
                            detail_text: Some(&last_detail),
                            batch_progress,
                        },
                    );
                }

                if progress_pct.is_some() {
                    continue;
                }

                let elapsed_secs = start_time
                    .elapsed()
                    .saturating_sub(crate::process::job_paused_duration())
                    .as_secs();
                if elapsed_secs > last_elapsed_sec {
                    last_elapsed_sec = elapsed_secs;
                    let elapsed_text = if elapsed_secs < 60 {
                        format!("{}s", elapsed_secs)
                    } else {
                        format!("{}m {}s", elapsed_secs / 60, elapsed_secs % 60)
                    };
                    last_detail = elapsed_text.clone();
                    notifier.update_job(
                        progress_handle,
                        &JobProgressUpdate {
                            headline,
                            source_value,
                            target_value,
                            percent: None,
                            detail_text: Some(&elapsed_text),
                            batch_progress,
                        },
                    );
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(anyhow::anyhow!("{}", t("err_unexpected_exit")));
            }
        }
    }
}

pub fn format_action_headline(target: &str, target_display: &str) -> String {
    match target {
        "compress" => t("notify_status_compressing").to_string(),
        "discord_20mb" | "discord_8mb" | "email_25mb" => {
            format!("{}: {}", t("notify_status_compressing"), target_display)
        }
        s if s.starts_with("target_") => {
            format!("{}: {}", t("notify_status_compressing"), target_display)
        }
        "web_opt" => t("notify_status_optimizing").to_string(),
        s if s.starts_with("resize_") => format!(
            "{}: {}",
            t("notify_status_resizing"),
            s.trim_start_matches("resize_")
        ),
        "strip-metadata" => t("notify_status_stripping").to_string(),
        "frames" | "images" => format!("{}: {}", t("notify_status_extracting"), target_display),
        "merge-pdf" => t("notify_status_merging").to_string(),
        _ => format!("{}: {}", t("notify_status_converting"), target_display),
    }
}

/// Çoklu görsel veya PDF dosyalarını tek bir PDF belgesinde birleştirir.
pub fn run_merge_pdf(
    files: &[PathBuf],
    custom_output_dir: Option<&Path>,
    dry_run: bool,
    policy: converter::OutputPolicy,
    notifier: &Notifier,
) -> Result<()> {
    if dry_run {
        println!(
            "[Dry Run] Planning merge into single PDF ({} input files):",
            files.len()
        );
        let first_stem = files
            .first()
            .and_then(|f| f.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("images");
        let target_dir = converter::get_output_dir(&files[0], custom_output_dir);
        let out_pdf = target_dir.join(format!("{}_merged.pdf", first_stem));
        for (i, f) in files.iter().enumerate() {
            println!("  {:2}. {}", i + 1, f.display());
        }
        println!("  -> Output: {}", out_pdf.display());
        println!(
            "  -> Collision: {}",
            if out_pdf.exists() {
                "yes (file exists)"
            } else {
                "none"
            }
        );
        println!("[Dry Run] Completed: 1 output file planned, 0 written.");
        return Ok(());
    }

    write_pid_lock();
    let orig_bytes: u64 = files
        .iter()
        .map(|f| f.metadata().map(|m| m.len()).unwrap_or(0))
        .sum();
    let headline = t("notify_status_merging");
    let source_label = format!("{} ({})", files.len(), format_bytes(orig_bytes));
    let mut progress_handle = notifier.start_job(&JobProgressUpdate {
        headline,
        source_value: &source_label,
        target_value: "PDF",
        percent: None,
        detail_text: Some("..."),
        batch_progress: Some((0, files.len() as u64)),
    });

    let (tx, rx) = std::sync::mpsc::channel();
    let merge_files = files.to_vec();
    let merge_out_dir = custom_output_dir.map(PathBuf::from);
    std::thread::spawn(move || {
        let res = converter::merge_images_to_pdf_with_policy(
            &merge_files,
            merge_out_dir.as_deref(),
            policy,
        );
        let _ = tx.send(WorkerProgressMsg::Done(res));
    });

    let merge_res = wait_for_worker_with_progress(
        &rx,
        notifier,
        &mut progress_handle,
        headline,
        &source_label,
        "PDF",
        Some((0, files.len() as u64)),
    );

    match merge_res {
        Ok(out_pdf) => {
            remove_pid_lock();
            let out_bytes = history::path_size_bytes(&out_pdf);
            let out_name = out_pdf
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("merged.pdf");
            let msg = format!(
                "{} images merged into single PDF:\n{}\n({} -> {})",
                files.len(),
                out_pdf.display(),
                format_bytes(orig_bytes),
                format_bytes(out_bytes)
            );
            println!("{}", msg);
            notifier.finish_progress(
                &mut progress_handle,
                t("notify_done_single"),
                &format!(
                    "{}\n{} -> {}",
                    out_name,
                    format_bytes(orig_bytes),
                    format_bytes(out_bytes)
                ),
            );

            let _ = add_history_entry(HistoryEntry {
                timestamp: history::current_timestamp(),
                target: "merge-pdf".into(),
                file_count: files.len(),
                original_size_bytes: orig_bytes,
                output_size_bytes: out_bytes,
                savings_percent: 0.0,
                status: "Success".into(),
                output_path: Some(out_pdf.to_string_lossy().to_string()),
            });
            Ok(())
        }
        Err(err) if crate::process::is_cancelled_error(&err) => {
            remove_pid_lock();
            let cancel_msg = t("err_job_cancelled");
            eprintln!("{}", cancel_msg);
            notifier.cancel_progress(&mut progress_handle, t("notify_cancelled"), &source_label);

            let _ = add_history_entry(HistoryEntry {
                timestamp: history::current_timestamp(),
                target: "merge-pdf".into(),
                file_count: files.len(),
                original_size_bytes: orig_bytes,
                output_size_bytes: 0,
                savings_percent: 0.0,
                status: "Cancelled".into(),
                output_path: None,
            });
            bail!("{}", cancel_msg);
        }
        Err(err) => {
            remove_pid_lock();
            let msg = format!("Failed to merge PDF:\n{:#}", err);
            eprintln!("{}", msg);
            notifier.error_progress(&mut progress_handle, t("notify_failed"), &msg);

            let _ = add_history_entry(HistoryEntry {
                timestamp: history::current_timestamp(),
                target: "merge-pdf".into(),
                file_count: files.len(),
                original_size_bytes: orig_bytes,
                output_size_bytes: 0,
                savings_percent: 0.0,
                status: "Failed".into(),
                output_path: None,
            });
            bail!("PDF merge failed");
        }
    }
}

/// Simülasyon (dry-run) kipinde dönüştürme planını ve çakışma durumunu yazdırır.
pub fn run_dry_run(files: &[PathBuf], opts: &ConvertOptions, force: bool) -> Result<()> {
    println!("[Dry Run] Planning conversion for {} file(s):", files.len());
    println!("  Target Action : {}", opts.target);
    println!("  Parallel Jobs : {}", opts.jobs);
    if let Some(dir) = &opts.custom_output_dir {
        println!("  Output Folder : {}", dir.display());
    }
    println!();

    let mut collisions = 0;
    let mut skipped = 0;
    let mut errors = 0;
    let mut planned_outputs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for (i, file) in files.iter().enumerate() {
        if file.as_os_str() != "-" && !file.exists() {
            println!(
                "  {:2}. {} -> [{}]",
                i + 1,
                file.display(),
                t("dry_run_file_not_found")
            );
            errors += 1;
            continue;
        }
        if opts.skip_same_ext && converter::should_skip_same_ext(file, &opts.target) {
            println!(
                "  {:2}. {} -> [{}]",
                i + 1,
                file.display(),
                t("msg_skipped_same_ext")
            );
            skipped += 1;
            continue;
        }
        match converter::plan_output_path(file, opts, force) {
            Ok((predicted, exists_on_disk)) => {
                let intra_conflict = planned_outputs.contains(&predicted);
                let resolved = if intra_conflict {
                    converter::next_free_path(&predicted, |p| {
                        planned_outputs.contains(p) || (!force && p.exists())
                    })
                } else {
                    predicted.clone()
                };
                let collision = exists_on_disk || intra_conflict || resolved != predicted;
                let status = if exists_on_disk && force && resolved == predicted {
                    collisions += 1;
                    "(overwriting existing)"
                } else if collision {
                    collisions += 1;
                    "(collision resolved with new name)"
                } else {
                    "(new file)"
                };
                let trash_note = if opts.delete_original {
                    " [move original to Trash]"
                } else {
                    ""
                };
                planned_outputs.insert(resolved.clone());
                println!(
                    "  {:2}. {} -> {} {}{}",
                    i + 1,
                    file.display(),
                    resolved.display(),
                    status,
                    trash_note
                );
            }
            Err(err) => {
                println!("  {:2}. {} -> [Error: {}]", i + 1, file.display(), err);
                errors += 1;
            }
        }
    }
    println!();
    println!(
        "[Dry Run] Completed: {} file(s) planned, {} skipped, {} collision(s), 0 files modified.",
        files.len().saturating_sub(skipped + errors),
        skipped,
        collisions
    );
    if errors > 0 {
        bail!("Dry run failed with {} error(s).", errors);
    }
    Ok(())
}

/// Tek dosya dönüştürme akışını yürütür, anlık D-Bus ilerleme çubuğu yayınlar ve geçmiş kaydını yazar.
pub fn run_single_conversion(
    file: &Path,
    opts: &ConvertOptions,
    orig_total_bytes: u64,
    target_display: &str,
    notifier: &Notifier,
) -> Result<()> {
    let file_name = file.file_name().and_then(|s| s.to_str()).unwrap_or("file");

    if opts.skip_same_ext && converter::should_skip_same_ext(file, &opts.target) {
        remove_pid_lock();
        println!("{}: {}", t("msg_skipped_same_ext"), file.display());
        notifier.success(
            t("notify_all_skipped"),
            &format!("{}: {}", file_name, t("msg_skipped_same_ext")),
        );
        return Ok(());
    }

    let headline = format_action_headline(&opts.target, target_display);
    let source_label = if orig_total_bytes > 0 {
        format!("{} ({})", file_name, format_bytes(orig_total_bytes))
    } else {
        file_name.to_string()
    };

    let mut progress_handle = notifier.start_job(&JobProgressUpdate {
        headline: &headline,
        source_value: &source_label,
        target_value: target_display,
        percent: None,
        detail_text: Some("..."),
        batch_progress: None,
    });

    let (tx, rx) = std::sync::mpsc::channel();
    let target_file = file.to_path_buf();
    let convert_opts = opts.clone();
    let progress_tx = tx.clone();
    std::thread::spawn(move || {
        let res = converter::convert_single_with_progress(
            &target_file,
            &convert_opts,
            move |pct, text| {
                let _ = progress_tx.send(WorkerProgressMsg::Progress(pct, text.to_string()));
            },
        );
        let _ = tx.send(WorkerProgressMsg::Done(res));
    });

    let convert_res = wait_for_worker_with_progress(
        &rx,
        notifier,
        &mut progress_handle,
        &headline,
        &source_label,
        target_display,
        None,
    );

    match convert_res {
        Ok(output) => {
            remove_pid_lock();
            let out_bytes = history::path_size_bytes(&output);
            let savings_str = calculate_savings_str(orig_total_bytes, out_bytes);
            let out_name = output
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("output");

            let msg = format!("Converted:\n{}\n{}", output.display(), savings_str);
            println!("{}", msg);
            notifier.finish_progress(
                &mut progress_handle,
                t("notify_done_single"),
                &format!("{}\n{}", out_name, savings_str),
            );

            let savings_pct = calculate_savings_pct(orig_total_bytes, out_bytes);
            let _ = add_history_entry(HistoryEntry {
                timestamp: history::current_timestamp(),
                target: opts.target.clone(),
                file_count: 1,
                original_size_bytes: orig_total_bytes,
                output_size_bytes: out_bytes,
                savings_percent: savings_pct,
                status: "Success".into(),
                output_path: Some(output.to_string_lossy().to_string()),
            });
            Ok(())
        }
        Err(err) if crate::process::is_cancelled_error(&err) => {
            remove_pid_lock();
            let cancel_msg = t("err_job_cancelled");
            eprintln!("{}", cancel_msg);
            notifier.cancel_progress(&mut progress_handle, t("notify_cancelled"), file_name);

            let _ = add_history_entry(HistoryEntry {
                timestamp: history::current_timestamp(),
                target: opts.target.clone(),
                file_count: 1,
                original_size_bytes: orig_total_bytes,
                output_size_bytes: 0,
                savings_percent: 0.0,
                status: "Cancelled".into(),
                output_path: None,
            });
            bail!("{}", cancel_msg);
        }
        Err(err) => {
            remove_pid_lock();
            let msg = format!("Failed to convert {}:\n{:#}", file.display(), err);
            eprintln!("{}", msg);
            notifier.error_progress(&mut progress_handle, file_name, &format!("{:#}", err));

            let _ = add_history_entry(HistoryEntry {
                timestamp: history::current_timestamp(),
                target: opts.target.clone(),
                file_count: 1,
                original_size_bytes: orig_total_bytes,
                output_size_bytes: 0,
                savings_percent: 0.0,
                status: "Failed".into(),
                output_path: None,
            });
            bail!("Conversion failed: {:#}", err);
        }
    }
}

/// Toplu dosya dönüştürme akışını Rayon iş parçacığı havuzuyla yürütür, anlık ilerleme çubuğu ve ETA yayınlar.
pub fn run_batch_conversion(
    files: &[PathBuf],
    opts: &ConvertOptions,
    orig_total_bytes: u64,
    target_display: &str,
    notifier: &Notifier,
) -> Result<()> {
    let total_count = files.len();
    let headline = format_action_headline(&opts.target, target_display);
    let initial_source = format!("[0/{}] ({})", total_count, format_bytes(orig_total_bytes));
    let mut progress_handle = notifier.start_job(&JobProgressUpdate {
        headline: &headline,
        source_value: &initial_source,
        target_value: target_display,
        percent: Some(0),
        detail_text: Some("0%"),
        batch_progress: Some((0, total_count as u64)),
    });

    let file_sizes: std::collections::HashMap<PathBuf, u64> = files
        .iter()
        .map(|f| (f.clone(), f.metadata().map(|m| m.len()).unwrap_or(0)))
        .collect();

    let batch_start = std::time::Instant::now();
    let mut last_notify_emit = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(1))
        .unwrap_or_else(std::time::Instant::now);
    let batch_result =
        converter::convert_batch_with_progress(files, opts, |curr, total, file, percent| {
            let file_name = file.file_name().and_then(|s| s.to_str()).unwrap_or("file");
            let elapsed = batch_start
                .elapsed()
                .saturating_sub(crate::process::job_paused_duration())
                .as_secs_f64();
            let eta_str = if curr > 0 && curr < total {
                let avg = elapsed / curr as f64;
                let rem_secs = (avg * (total - curr) as f64).round() as u64;
                if rem_secs < 60 {
                    format!(" (ETA: {}s)", rem_secs)
                } else {
                    format!(" (ETA: {}m {}s)", rem_secs / 60, rem_secs % 60)
                }
            } else {
                String::new()
            };
            if curr == 1 || curr == total || last_notify_emit.elapsed().as_millis() >= 150 {
                let source_val = format!("[{}/{}] {}", curr, total, file_name);
                let progress_text = format!("{}%{}", percent, eta_str);
                notifier.update_job(
                    &mut progress_handle,
                    &JobProgressUpdate {
                        headline: &headline,
                        source_value: &source_val,
                        target_value: target_display,
                        percent: Some(percent),
                        detail_text: Some(&progress_text),
                        batch_progress: Some((curr as u64, total as u64)),
                    },
                );
                last_notify_emit = std::time::Instant::now();
            }
            println!(
                "[{}/{}] {} ({}%{})",
                curr, total, file_name, percent, eta_str
            );
        });

    remove_pid_lock();

    let success_count = batch_result.succeeded.len();
    let skipped_count = batch_result.skipped.len();
    let fail_count = batch_result.failed.len();

    let skipped_orig_bytes: u64 = batch_result
        .skipped
        .iter()
        .map(|p| file_sizes.get(p).copied().unwrap_or(0))
        .sum();
    let converted_orig_bytes = orig_total_bytes.saturating_sub(skipped_orig_bytes);

    let out_total_bytes: u64 = batch_result
        .succeeded
        .iter()
        .map(|path| history::path_size_bytes(path))
        .sum();
    let savings_str = calculate_savings_str(converted_orig_bytes, out_total_bytes);
    let savings_pct = calculate_savings_pct(converted_orig_bytes, out_total_bytes);

    if skipped_count > 0 {
        println!(
            "Batch conversion finished: {} succeeded, {} skipped, {} failed. {}",
            success_count, skipped_count, fail_count, savings_str
        );
    } else {
        println!(
            "Batch conversion finished: {} succeeded, {} failed. {}",
            success_count, fail_count, savings_str
        );
    }

    for (file, err) in &batch_result.failed {
        eprintln!("Error ({}): {}", file.display(), err);
    }

    let _ = add_history_entry(HistoryEntry {
        timestamp: history::current_timestamp(),
        target: opts.target.clone(),
        file_count: total_count,
        original_size_bytes: converted_orig_bytes,
        output_size_bytes: out_total_bytes,
        savings_percent: savings_pct,
        status: if batch_result.cancelled {
            "Cancelled".into()
        } else if fail_count == 0 {
            "Success".into()
        } else {
            "Partial".into()
        },
        output_path: batch_result
            .succeeded
            .first()
            .map(|p| p.to_string_lossy().to_string()),
    });

    if batch_result.cancelled {
        notifier.cancel_progress(
            &mut progress_handle,
            t("notify_cancelled"),
            &format!("{} {}", success_count, t("label_files_converted")),
        );
        bail!("{}", t("err_job_cancelled"));
    } else if fail_count == 0 && success_count == 0 && skipped_count > 0 {
        notifier.finish_progress(
            &mut progress_handle,
            t("notify_all_skipped"),
            &format!("{} {}", skipped_count, t("label_skipped")),
        );
    } else if fail_count == 0 {
        let summary = if skipped_count > 0 {
            format!(
                "{} {}, {} {} • {}",
                success_count,
                t("label_files_converted"),
                skipped_count,
                t("label_skipped"),
                savings_str
            )
        } else {
            format!(
                "{} {} • {}",
                success_count,
                t("label_files_converted"),
                savings_str
            )
        };
        notifier.finish_progress(&mut progress_handle, t("notify_done_batch"), &summary);
    } else if success_count > 0 || skipped_count > 0 {
        notifier.finish_progress(
            &mut progress_handle,
            t("notify_partial_batch"),
            &format!(
                "{} {}, {} {} • {}",
                success_count,
                t("label_succeeded"),
                fail_count,
                t("label_failed"),
                savings_str
            ),
        );
    } else {
        notifier.error_progress(
            &mut progress_handle,
            t("notify_failed"),
            &format!("{} {}", fail_count, t("label_failed")),
        );
        bail!("{}", t("err_batch_all_failed"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_action_headline_variants() {
        let comp = format_action_headline("compress", "Compress");
        assert!(!comp.is_empty());

        let strip = format_action_headline("strip-metadata", "Strip Metadata");
        assert!(!strip.is_empty());
        assert_ne!(strip, comp);

        let webm = format_action_headline("webm", "WEBM");
        assert!(webm.ends_with(": WEBM"));

        let resize = format_action_headline("resize_1080p", "Resize (1080p)");
        assert!(resize.ends_with(": 1080p"));
    }
}
