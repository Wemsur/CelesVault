use crate::{api::{CaptureSettings, SourceRule}, engine::{lock, Shared}, secure_fs};
use std::{path::{Path,PathBuf}, sync::{Arc,Mutex,RwLock,atomic::{AtomicBool,Ordering},mpsc}, time::{Duration,Instant}};
use probe::{etw::{Collector,TraceSession}, filter::{self,Scope}, model::ProcessInfo, windows};
pub mod probe;

fn forbidden_process(name: &str) -> bool {
    ["system","system.exe","explorer.exe","dllhost.exe","prevhost.exe","svchost.exe","searchindexer.exe"]
        .contains(&name.to_ascii_lowercase().as_str())
}
pub fn validate_settings(settings: CaptureSettings) -> Result<CaptureSettings,String> {
    crate::config::validate_capture(settings)
}

pub fn source_defaults() -> Vec<SourceRule> {
    let mut roots = windows::default_roots();
    for drive in windows::drives() {
        if drive.selected_automatically || drive.root.eq_ignore_ascii_case("D:\\") { roots.push(drive.root); }
    }
    roots.into_iter().map(|path| SourceRule {path,recursive:true}).collect()
}

fn scope(settings: &CaptureSettings, root: &Path, drives: &[probe::model::DriveInfo]) -> Scope {
    let mut roots: Vec<String> = settings.sources.iter().map(|s| s.path.clone()).collect();
    if settings.include_default_sources {
        roots.extend(windows::default_roots());
        roots.extend(drives.iter().filter(|d| d.root.eq_ignore_ascii_case("D:\\")).map(|d|d.root.clone()));
    }
    if settings.include_usb { roots.extend(drives.iter().filter(|d|d.selected_automatically).map(|d|d.root.clone())); }
    let mut excluded = settings.excluded_paths.clone();
    excluded.push(root.to_string_lossy().into_owned());
    for name in ["TEMP","TMP"] { if let Ok(temp)=std::env::var(name) { excluded.push(temp); } }
    if let Ok(windir)=std::env::var("WINDIR") { excluded.push(format!("{windir}\\Temp")); }
    let mut scope = Scope::new(roots,excluded,&settings.extensions.join(","));
    windows::update_scope(&mut scope,drives,false);
    scope
}
fn source_allowed(path: &str, settings: &CaptureSettings, active: &Scope) -> bool {
    if !active.matches(path) || temporary(path) { return false; }
    let explicit = settings.sources.iter().any(|s| filter::under(path,&s.path) &&
        (s.recursive || Path::new(path).parent().is_some_and(|p| filter::normalize(&p.to_string_lossy()).eq_ignore_ascii_case(&filter::normalize(&s.path)))));
    let implicit = active.roots.iter().filter(|r| !settings.sources.iter().any(|s| filter::normalize(r).eq_ignore_ascii_case(&filter::normalize(&s.path))))
        .any(|r|filter::under(path,r));
    explicit || implicit
}
pub fn temporary(path: &str) -> bool {
    let name = path.rsplit(['\\','/']).next().unwrap_or(path).to_ascii_lowercase();
    name.starts_with("~$") || name.starts_with(".~") || name.starts_with('~')
        || name.ends_with(".tmp") || name.ends_with(".temp") || name.ends_with(".part")
        || path.split(['\\','/']).any(|p| ["temp","tmp"].contains(&p.to_ascii_lowercase().as_str()))
}
fn wps_root(path: &str) -> Option<String> {
    let path = PathBuf::from(path);
    // 从实际 WPS 主程序路径识别安装树，不猜盘根/任意父目录。
    path.ancestors().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("WPS Office")))
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| path.ancestors().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("office6")))
            .map(|p|p.to_string_lossy().into_owned()))
}
fn process_allowed(process: &ProcessInfo, settings: &CaptureSettings, installs: &[String]) -> bool {
    let Some(path) = process.executable_path.as_deref() else { return false; };
    let name = path.rsplit(['\\','/']).next().unwrap_or("").to_ascii_lowercase();
    if forbidden_process(&name) { return false; }
    let main = settings.process_names.iter().any(|p|p.eq_ignore_ascii_case(&name))
        || settings.process_paths.iter().any(|p|filter::normalize(p).eq_ignore_ascii_case(&filter::normalize(path)));
    main || (settings.mode=="loose" && installs.iter().any(|root|filter::under(path,root)))
}
fn install_paths(settings: &CaptureSettings) -> Vec<String> {
    let mut paths = settings.wps_install_paths.clone();
    let (processes,_) = windows::snapshot();
    for pid in processes.keys() {
        if let Some(p)=windows::process_info(*pid) {
            if process_allowed(&p,&CaptureSettings {mode:"strict".into(),..settings.clone()},&[])
                && let Some(root)=p.executable_path.as_deref().and_then(wps_root)
                && !paths.iter().any(|p|filter::normalize(p).eq_ignore_ascii_case(&filter::normalize(&root))) {
                    paths.push(root);
            }
        }
        if paths.len()>=128 { break; }
    }
    paths
}

fn fresh_event(observed:u64,actual:u64,observed_after:u64,actual_after:u64)->bool {
    observed>observed_after && actual>actual_after
}
fn admission(inner:&crate::engine::Inner,settings:&CaptureSettings,event:&probe::model::FileEvent)->Result<crate::storage::CaptureAdmission,String> {
    use crate::storage::CaptureAdmission;
    if inner.paused || inner.switching || inner.shutdown
        || !fresh_event(event.observed_unix_ms,event.event_unix_ms,inner.capture_resume_after,inner.capture_event_after) {return Ok(CaptureAdmission::Rejected);}
    let store=inner.store.as_ref().ok_or("数据目录未配置")?;
    if &store.settings!=settings {return Ok(CaptureAdmission::Rejected);}
    store.capture_admission(event.event_unix_ms)
}

pub(crate) fn admitted_source<T>(shared:&Shared,settings:&CaptureSettings,event:&probe::model::FileEvent,stop:&AtomicBool,
    open:impl FnOnce()->Result<T,String>)->Result<Option<T>,String> {
    admitted_source_at(shared,settings,event,stop,crate::storage::now_ms,open)
}
pub(crate) fn admitted_source_at<T>(shared:&Shared,settings:&CaptureSettings,event:&probe::model::FileEvent,stop:&AtomicBool,
    now:impl FnOnce()->u64,open:impl FnOnce()->Result<T,String>)->Result<Option<T>,String> {
    use crate::storage::CaptureAdmission;
    // 调课与首次打开串行，但不能在阻塞 I/O 期间持有 worker 所需的 inner 锁。
    let _course=lock(&shared.course_admission)?;
    let mut inner=lock(&shared.inner)?;
    if stop.load(Ordering::Acquire) {return Ok(None);}
    match admission(&inner,settings,event)? {
        CaptureAdmission::Allowed=>{drop(inner);open().map(Some)},
        CaptureAdmission::Rejected=>Ok(None),
        CaptureAdmission::Excluded(course)=>{
            let now=now();
            // 与首次 metadata opener 共用原有准入锁；仅明确的科目排除可登记提示。
            shared.refresh_notice(&mut inner,now)?;
            if crate::notice::state::eligible(&inner) && course.contains(event.event_unix_ms) && course.contains(now) {
                let store=inner.store.as_ref().ok_or("数据目录未配置")?;
                if store.bundle.app.excluded_course_notice_enabled
                    && matches!(store.capture_admission(now)?,CaptureAdmission::Excluded(ref current) if current==&course) {
                    let root=store._root_guard.identity()?;
                    let inner=&mut *inner;
                    let app=&inner.store.as_ref().ok_or("数据目录未配置")?.bundle.app;
                    if inner.excluded_notice.register(root,inner.notice_root_generation,course,app,now)? {shared.notice_signal.notify()?;}
                }
            }
            Ok(None)
        },
    }
}

/// 原始事件队列严格有界；ETW 回调只解析/关联/try_send，不做摘要、复制或 DB。
pub fn run(shared: Arc<Shared>, stop: Arc<AtomicBool>, started:mpsc::Sender<()>) -> Result<(),String> {
    let initial=(|| {
        let inner=lock(&shared.inner)?;
        let store=inner.store.as_ref().ok_or("尚未配置数据目录")?;
        store.validate()?;
        Ok::<_,String>((store.settings.clone(),store.root.clone(),store.display_root()?))
    })();
    let (settings,root,mut display_root)=match initial {
        Ok(value)=>value,Err(error)=>{shared.capture_error(error);return Ok(());}
    };
    windows::STOP_REQUESTED.store(false,Ordering::Release);
    let mut settings=settings;
    let mut installs=install_paths(&settings);
    let active=Arc::new(RwLock::new(scope(&settings,&display_root,&windows::drives())));
    let (tx,rx)=mpsc::sync_channel(512);
    let collector=Arc::new(Mutex::new(Collector::new(active.clone(),tx)));
    if stop.load(Ordering::Acquire) {return Ok(());}
    let mut trace=match TraceSession::start(collector.clone()) {
        Ok(trace)=>trace,
        Err((error,uncertain))=>{shared.capture_error(error.clone());return if uncertain {Err(error)} else {Ok(())};}
    };
    if !stop.load(Ordering::Acquire) {shared.capture_started();let _=started.send(());}
    drop(started);
    let mut refreshed=Instant::now();
    let mut unknown=0u64;
    let mut rejected_identity=0u64;
    while !stop.load(Ordering::Acquire) {
        if windows::STOP_REQUESTED.load(Ordering::Acquire) || trace.consumer_finished() {
            shared.capture_error("ETW 消费线程已中止；未模拟监测成功".into());break;
        }
        if refreshed.elapsed()>=Duration::from_secs(2) {
            let refreshed_root=(|| {
                let inner=lock(&shared.inner)?;let store=inner.store.as_ref().ok_or("数据目录未配置")?;
                store.validate()?;Ok::<_,String>((store.settings.clone(),store.display_root()?))
            })();
            match refreshed_root {Ok((current,path))=>{settings=current;display_root=path;},Err(error)=>{shared.capture_error(error);break;}}
            let drives=windows::drives();
            if let Ok(mut s)=active.write() { *s=scope(&settings,&display_root,&drives); }
            installs=install_paths(&settings);
            let counters=collector.lock().unwrap_or_else(|p|p.into_inner()).counters.clone();
            let health=trace.health();
            if health.query_code != 0 {shared.capture_error(format!("ETW 会话健康查询失败：Win32={}",health.query_code));break;}
            shared.capture_health(counters,health,unknown,rejected_identity);
            refreshed=Instant::now();
        }
        let event=match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(e)=>e,Err(mpsc::RecvTimeoutError::Timeout)=>continue,Err(_)=>break,
        };
        if ![64,67].contains(&event.opcode) { continue; }
        if lock(&shared.inner).map(|i|i.paused || i.switching || i.shutdown || !fresh_event(event.observed_unix_ms,event.event_unix_ms,i.capture_resume_after,i.capture_event_after)).unwrap_or(true) { continue; }
        // 设置只经一次事务落库；候选处理前刷新规则，不能继续按已取消的旧规则收纳。
        let current_settings=(|| {let inner=lock(&shared.inner)?;let store=inner.store.as_ref().ok_or("数据目录未配置")?;
            store.validate()?;Ok::<_,String>((store.settings.clone(),store.display_root()?))})();
        match current_settings {
            Ok((current,path)) if current!=settings=>{
                settings=current;display_root=path;
                match active.write() {Ok(mut scope_guard)=>*scope_guard=scope(&settings,&display_root,&windows::drives()),Err(_)=>{shared.capture_error("监测范围锁已损坏".into());break;}}
                installs=install_paths(&settings);
            }
            Ok(_)=>(),Err(error)=>{shared.capture_error(error);break;}
        }
        let Some(process)=&event.process else {unknown=unknown.saturating_add(1);continue;};
        if process.executable_path.is_none() {unknown=unknown.saturating_add(1);continue;}
        if !process_allowed(process,&settings,&installs) {continue;}
        if !active.read().map(|s|source_allowed(&event.path,&settings,&s)).unwrap_or(false) {continue;}
        let opened=match admitted_source(&shared,&settings,&event,&stop,||
            secure_fs::local_path(&event.path).and_then(|p|secure_fs::Opened::source(&p,true))) {
            Ok(Some(file))=>file,Ok(None)=>continue,
            Err(error)=>{rejected_identity=rejected_identity.saturating_add(1);shared.note_capture_error(error);continue;}
        };
        let candidate_guid=match secure_fs::guid_path(&opened.file) {
            Ok(path)=>path,Err(error)=>{rejected_identity=rejected_identity.saturating_add(1);shared.note_capture_error(error);continue;}
        };
        if filter::under(&candidate_guid.to_string_lossy(),&root.to_string_lossy()) {continue;}
        let snapshot=match secure_fs::snapshot(&opened.file) {
            Ok(info)=>info,Err(error)=>{rejected_identity=rejected_identity.saturating_add(1);shared.note_capture_error(error);continue;}
        };
        let _candidate_source=match shared.activity.source(&snapshot.identity.volume_name) {
            Ok(token)=>token,Err(error)=>{rejected_identity=rejected_identity.saturating_add(1);shared.note_capture_error(error);continue;}
        };
        drop(opened);
        // 锁内重复检查最新资格，再由 Store::accept 复核后物化课次和写入。
        let result=(|| {
            let mut inner=lock(&shared.inner)?;
            if stop.load(Ordering::Acquire) || inner.paused || inner.switching || inner.shutdown
                || !fresh_event(event.observed_unix_ms,event.event_unix_ms,inner.capture_resume_after,inner.capture_event_after) {return Ok(false);}
            let store=inner.store.as_mut().ok_or("尚未配置数据目录")?;
            if store.settings!=settings {return Ok(false);}
            let accepted=store.accept(event.path,snapshot.identity,snapshot.size,event.event_unix_ms)?;
            if accepted {inner.record_capture_activity(crate::api::CaptureActivityKind::Detected);}
            Ok(accepted)
        })();
        match result {Ok(true)=>shared.wake.notify_all(),Ok(false)=>(),Err(error)=>shared.note_capture_error(error)}
    }
    let health=trace.stop(); // 只停止独立 GUID_NULL 会话，并回收 consumer 所有权。
    let counters=collector.lock().unwrap_or_else(|p|p.into_inner()).counters.clone();
    let stopped=health.stop_code==0 && health.consumer_joined
        && [0,windows_sys::Win32::Foundation::ERROR_CTX_CLOSE_PENDING].contains(&health.close_code)
        && health.consumer_code.is_some();
    let error=(!stopped).then(||format!("ETW 会话 {} 未确认正常停止：停止码 {}，关闭码 {}",trace.name,health.stop_code,health.close_code));
    shared.capture_health(counters,health,unknown,rejected_identity);
    if let Some(error)=error {return Err(error);}
    if !stop.load(Ordering::Acquire) {shared.capture_error("ETW 监测已停止".into());}
    Ok(())
}
