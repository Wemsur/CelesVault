/// 仅原生宿主使用的最小进程内协议；不包含文件名、路径或内部科目 ID。
#[derive(Clone, Debug, PartialEq)]
pub struct ExcludedCourseNotice {
    pub generation:u64, pub course_id:String, pub subject_name:String, pub end_unix_ms:u64,
    pub theme:String, pub hue:u32, pub scale_percent:u32,
    pub pointer_position:Option<(i32,i32)>,
}
#[derive(Clone, Debug)]
pub struct ExcludedNoticeUpdate {
    pub revision:u64, pub notice:Option<ExcludedCourseNotice>, pub shutdown:bool,
}

#[cfg(windows)]
pub(crate) mod state {
    use super::*;
    use crate::{api::AppSettings, engine::{lock, Inner}, secure_fs::Identity, storage::{self, CaptureAdmission, ExcludedCourse}};
    use std::sync::{Condvar,Mutex};

    const MAX_SEEN:usize=4096;
    struct Seen {root:Identity,course_id:String,date:String}
    struct Pending {root_generation:u64,course:ExcludedCourse,notice:ExcludedCourseNotice}
    #[derive(Default)]
    pub(crate) struct State {seen:Vec<Seen>,pending:Option<Pending>,generation:u64}
    /// 锁序固定为 inner → revision。等待只持 revision，不持 inner；醒来后先释放 revision。
    #[derive(Default)]
    pub(crate) struct Signal {pub revision:Mutex<u64>,pub changed:Condvar}
    impl Signal {
        pub fn notify(&self)->Result<(),String> {
            let mut revision=lock(&self.revision)?;
            *revision=revision.saturating_add(1);self.changed.notify_all();Ok(())
        }
    }
    impl State {
        pub fn invalidate(&mut self)->bool {self.pending.take().is_some()}
        pub fn finish(&mut self,generation:u64)->bool {
            if self.pending.as_ref().is_some_and(|p|p.notice.generation==generation) {self.invalidate()} else {false}
        }
        pub fn notice(&self)->Option<ExcludedCourseNotice> {self.pending.as_ref().map(|p|p.notice.clone())}
        pub fn register(&mut self,root:Identity,root_generation:u64,course:ExcludedCourse,app:&AppSettings,now:u64)->Result<bool,String> {
            let date=storage::event_date(now)?;
            // 仅清理已过期日期；同日调课/改科目、暂停和监测重启不释放机会。
            self.seen.retain(|s|s.date>=date);
            if self.seen.iter().any(|s|s.root==root && s.course_id==course.course_id) {return Ok(false);}
            // 不驱逐仍有效的记录；容量耗尽时拒绝新提示，不能借淘汰重新刷屏。
            if self.seen.len()>=MAX_SEEN || self.pending.is_some() {return Ok(false);}
            let Some(generation)=self.generation.checked_add(1) else {return Ok(false);};
            self.generation=generation;
            self.seen.push(Seen {root,course_id:course.course_id.clone(),date});
            let notice=ExcludedCourseNotice {generation,course_id:course.course_id.clone(),subject_name:course.subject_name.clone(),
                end_unix_ms:course.end_unix_ms,theme:app.appearance.theme.clone(),hue:app.appearance.hue,scale_percent:app.scale_percent,
                pointer_position:pointer_position()};
            self.pending=Some(Pending {root_generation,course,notice});Ok(true)
        }
        pub fn valid(&self,inner:&Inner,now:u64)->Result<bool,String> {
            let Some(pending)=&self.pending else {return Ok(true);};
            if !eligible(inner) || pending.root_generation!=inner.notice_root_generation || !pending.course.contains(now) {return Ok(false);}
            let store=inner.store.as_ref().ok_or("数据目录尚未配置")?;
            let app=&store.bundle.app;
            if !app.excluded_course_notice_enabled || pending.notice.theme!=app.appearance.theme
                || pending.notice.hue!=app.appearance.hue || pending.notice.scale_percent!=app.scale_percent {return Ok(false);}
            Ok(matches!(store.capture_admission(now)?,CaptureAdmission::Excluded(course) if course==pending.course))
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        fn root(n:u8)->Identity {Identity {volume_serial:n as u64,volume_name:"test".into(),file_id:[n;16],created:1}}
        fn course(id:String,now:u64)->ExcludedCourse {ExcludedCourse {course_id:id,subject_id:"excluded".into(),subject_name:"排除".into(),start_unix_ms:now,end_unix_ms:now+1000}}
        #[test]
        fn bounded_dedup_never_evicts_live_courses_and_single_slot_does_not_queue() {
            let now=storage::now_ms();let app=AppSettings::default();let mut state=State::default();
            assert!(state.register(root(1),1,course("first".into(),now),&app,now).unwrap());
            assert!(!state.register(root(1),1,course("second".into(),now),&app,now).unwrap());
            state.invalidate();
            // 未登记的第二个槽位不留队列；原 first 机会则永久消耗至过期日期。
            assert!(state.register(root(1),1,course("second".into(),now),&app,now).unwrap());state.invalidate();
            for n in 2..MAX_SEEN {
                assert!(state.register(root(1),1,course(format!("course-{n}"),now),&app,now).unwrap());state.invalidate();
            }
            assert_eq!(state.seen.len(),MAX_SEEN);
            assert!(!state.register(root(1),1,course("overflow".into(),now),&app,now).unwrap());
            assert!(!state.register(root(1),1,course("first".into(),now),&app,now).unwrap());
            state.seen.iter_mut().for_each(|seen|seen.date="1970-01-01".into());
            assert!(state.register(root(1),1,course("new-day".into(),now),&app,now).unwrap());assert_eq!(state.seen.len(),1);
        }
    }
    fn pointer_position()->Option<(i32,i32)> {
        let mut point=windows_sys::Win32::Foundation::POINT::default();
        (unsafe {windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point)}!=0).then_some((point.x,point.y))
    }
    pub(crate) fn eligible(inner:&Inner)->bool {
        !inner.paused && !inner.switching && !inner.shutdown && inner.capture_running
            && inner.capture_error.is_none() && inner.worker_error.is_none()
    }
}
