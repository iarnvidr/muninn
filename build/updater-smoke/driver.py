#!/usr/bin/env python3
"""Exercise the registered updater and application APIs in a real native app."""
import json, math, os, pathlib, plistlib, subprocess, sys, time
from enum import Enum

from smoke_protocol import (AUDIT_CAPTURE, HEALTHY_FLAGS, ProtocolError, app_logs, capture_audit,
                            diagnose_client_resume, diagnose_transfer_failure, failed_flags, healthy_plan,
                            verify_audit, verify_transfer, wait_install_exit)
from throttle_server import (MAX_RATE, RESUME_HEADERS_MONOTONIC, RESUME_MIDPOINT,
                             paced_chunk_size, shared_monotonic_clock)

class _Milestone(Enum):
    BUNDLE_SETUP = 'bundle_setup'
    FIRST_AUTHENTICATED_SETTINGS_REPLY = 'first_authenticated_settings_reply'
    IDENTITY_DISCOVERY = 'identity_discovery'
    READY_DOWNLOAD = 'ready_download'
    READY_DOWNLOAD_TRANSFER_REJECTED = 'ready_download_transfer_rejected'
    READY_DOWNLOAD_UPDATER_FAILED = 'ready_download_updater_failed'
    READY_DOWNLOAD_EARLY = 'ready_download_early'
    READY_DOWNLOAD_LATE = 'ready_download_late'
    READY_DOWNLOAD_DEADLINE_NO_READY = 'ready_download_deadline_no_ready'
    READY_DOWNLOAD_DEADLINE_NO_INITIAL = 'ready_download_deadline_no_initial'
    READY_DOWNLOAD_DEADLINE_INITIAL_ONLY = 'ready_download_deadline_initial_only'
    READY_DOWNLOAD_DEADLINE_RESUME_INCOMPLETE = 'ready_download_deadline_resume_incomplete'
    READY_DOWNLOAD_DEADLINE_RESUME_ACCEPTED = 'ready_download_deadline_resume_accepted'
    READY_DOWNLOAD_DEADLINE_RESUME_HEADERS = 'ready_download_deadline_resume_headers'
    READY_DOWNLOAD_DEADLINE_CLIENT_RESUMED = 'ready_download_deadline_client_resumed'
    READY_DOWNLOAD_DEADLINE_CLIENT_PROGRESS_EARLY = 'ready_download_deadline_client_progress_early'
    READY_DOWNLOAD_DEADLINE_CLIENT_PROGRESS_LATE = 'ready_download_deadline_client_progress_late'
    READY_DOWNLOAD_DEADLINE_CLIENT_BACKOFF = 'ready_download_deadline_client_backoff'
    READY_DOWNLOAD_DEADLINE_CLIENT_COMPLETE = 'ready_download_deadline_client_complete'
    READY_DOWNLOAD_DEADLINE_RESUME_FLUSHED = 'ready_download_deadline_resume_flushed'
    READY_DOWNLOAD_DEADLINE_SERVER_COMPLETE = 'ready_download_deadline_server_complete'
    READY_DOWNLOAD_BRIDGE = 'ready_download_bridge'
    RESUME_PROOF = 'resume_proof'
    READY_OFFLINE_RETENTION = 'ready_offline_retention'
    INSTALL_EXIT = 'install_exit'
    RELAUNCH_RESPONSE = 'relaunch_response'
    RELAUNCH_IDENTITY = 'relaunch_identity'
    AUDIT_PERSISTENCE = 'audit_persistence'
    TAMPER = 'tamper'
    CLEANUP = 'cleanup'


class _ClientDeadlineProgress(Enum):
    ADVANCED_NEAR_DEADLINE = 'client_progress_advanced_near_deadline'
    UNKNOWN = 'client_progress_unknown'


class _ResumeFloor(Enum):
    AFTER_DEADLINE = 'resume_floor_after_deadline'
    BEFORE_DEADLINE = 'resume_floor_before_deadline'
    MIDPOINT_CAP_AFTER_DEADLINE = 'resume_midpoint_cap_after_deadline'


def _record_failure(root, milestone, progress=None, floor=None, midpoint_floor=None):
    # Only the outer wrapper emits an annotation. Keep the first terminal
    # milestone, not exception text or anything read from the app or feed.
    try:
        with (root / '.failure-milestone').open('x', encoding='ascii') as marker:
            suffix = ''.join(' ' + label.value for label in (progress, floor, midpoint_floor) if label is not None)
            marker.write(milestone.value + suffix + '\n')
    except OSError:
        pass  # The diagnostic must not replace the original exit status.


mode, root_arg, app_arg = sys.argv[1:]
root, app = pathlib.Path(root_arg), pathlib.Path(app_arg)
def executable(bundle):
    info=plistlib.loads((bundle/'Contents/Info.plist').read_bytes())
    return (bundle/'Contents/MacOS'/info['CFBundleExecutable']).resolve()

def bridge(expression, deadline=None, *, note_failure=None):
    end=time.monotonic()+40
    if deadline is not None: end=min(end,deadline)
    ident='updater-'+str(time.time_ns()); d=pathlib.Path(os.environ['MUNINN_E2E_DIR'])
    command=d/(ident+'.cmd.json')
    tmp=command.with_suffix('.tmp')
    tmp.write_text(json.dumps({'id':ident,'op':'eval','target':'chrome','js':f'return await ({expression});'}))
    os.replace(tmp,command)
    result=d/(ident+'.res.json')
    try:
        while time.monotonic()<end:
            if result.exists():
                try:
                    value=json.loads(result.read_text())
                except json.JSONDecodeError:
                    pass  # Defensively retry malformed replies; the bridge publishes atomically.
                else:
                    if isinstance(value,dict) and value.get('error'):
                        if note_failure is not None: note_failure(_Milestone.READY_DOWNLOAD_BRIDGE)
                        raise RuntimeError('native E2E command failed')
                    return value
            time.sleep(max(0,min(.1,end-time.monotonic())))
        if note_failure is not None:
            # The elapsed cap may be the bridge's own, not the download's.
            note_failure(_Milestone.READY_DOWNLOAD_DEADLINE_NO_READY
                         if end==deadline else _Milestone.READY_DOWNLOAD_BRIDGE)
        raise RuntimeError('native E2E bridge timed out')
    finally:
        (d/(ident+'.cmd.json')).unlink(missing_ok=True); result.unlink(missing_ok=True)
def invoke(name,args=None,deadline=None,*,note_failure=None):
    return bridge(f'Muninn.invoke({json.dumps(name)},{json.dumps(args or {})})',deadline,note_failure=note_failure)
def native_state():
    ident='updater-state-'+str(time.time_ns()); d=pathlib.Path(os.environ['MUNINN_E2E_DIR'])
    command=d/(ident+'.cmd.json'); result=d/(ident+'.res.json')
    tmp=command.with_suffix('.tmp')
    tmp.write_text(json.dumps({'id':ident,'op':'state','target':'chrome','args':{}}))
    os.replace(tmp,command)
    try:
        end=time.monotonic()+40
        while time.monotonic()<end:
            if result.exists(): return json.loads(result.read_text())
            time.sleep(.1)
        raise RuntimeError('native state bridge timed out')
    finally:
        command.unlink(missing_ok=True); result.unlink(missing_ok=True)
def schedule_install():
    # Return from eval immediately; updater restart may destroy the bridge/webview.
    return bridge('(() => { window.__updaterSmokeInstallRejected = false; '
                  'setTimeout(() => { Muninn.invoke("updater_install").catch(() => { '
                  'window.__updaterSmokeInstallRejected = true; }); }, 150); '
                  'return {scheduled:true}; })()')
def probe_install_rejection(deadline):
    return bridge('window.__updaterSmokeInstallRejected === true', deadline)
def api(method,path,body=None):
    args=f'{json.dumps(method)},{json.dumps(path)}'
    if body is not None: args+=','+json.dumps(body)
    return bridge(f'Muninn.api({args})')
def valid_settings(value):
    return isinstance(value,dict) and isinstance(value.get('theme'),str) and bool(value['theme'])
def wait_settings(timeout=90):
    end=time.monotonic()+timeout
    while time.monotonic()<end:
        try:
            settings=api('GET','/api/settings')
            if valid_settings(settings): return settings
        except (RuntimeError,OSError,ValueError): pass
        time.sleep(.25)
    raise RuntimeError('application settings API did not become ready')
def launch(version):
    env=os.environ.copy(); env['MUNINN_UPDATER_SMOKE_CURRENT_VERSION']=version
    return subprocess.Popen([str(binary),'--native-ui-smoke','--updater-smoke'],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
def wait_state(proc,wanted,deadline=None,*,note_failure=None,observe_pending=None):
    end=deadline if deadline is not None else time.monotonic()+180
    while (poll_started := time.monotonic())<end:
        if proc.poll() is not None: raise RuntimeError('native app exited prematurely')
        state=invoke('updater_status',deadline=end,note_failure=note_failure)
        if not isinstance(state,dict):
            if note_failure is not None: note_failure(_Milestone.READY_DOWNLOAD_BRIDGE)
            raise RuntimeError('invalid updater status response')
        if state.get('state') in wanted: return state
        if observe_pending is not None:
            observe_pending(state, poll_started, time.monotonic())
        time.sleep(max(0,min(.25,end-time.monotonic())))
    if note_failure is not None: note_failure(_Milestone.READY_DOWNLOAD_DEADLINE_NO_READY)
    raise RuntimeError('updater status timeout')

class _DownloadPollProgress:
    def __init__(self, size, deadline):
        self.size = size
        self.deadline = deadline
        self.latest = self.advance = None

    def observe(self, status, started, received):
        if received >= self.deadline:
            return
        offset, total = status.get('downloaded'), status.get('content_length')
        if (status.get('state') != 'downloading' or type(offset) is not int
                or type(total) is not int or total != self.size or not 0 <= offset <= total):
            self.latest = self.advance = None
            return
        previous = self.latest
        self.latest = (started, offset)
        if previous is None or offset < previous[1]:
            self.advance = None
        elif offset > previous[1]:
            self.advance = (previous[0], received)

    def classify(self):
        if self.advance is not None:
            start, end = self.advance
            if self.deadline - 10 <= start <= end < self.deadline:
                return _ClientDeadlineProgress.ADVANCED_NEAR_DEADLINE
        return _ClientDeadlineProgress.UNKNOWN


def _note_download_failure(observation):
    global milestone
    milestone=observation

def _deadline_snapshot_milestone(proof, plan):
    if (not isinstance(proof, dict) or proof.get('rejected') is not False
            or proof.get('rejection_reason') is not None):
        return None
    size, cut, initial, resume, completed = (
        proof.get(key) for key in ('size', 'cut', 'initial_requests', 'resume_requests', 'completed'))
    if (any(type(value) is not int for value in (size, cut, initial, resume))
            or (size, cut) != (plan.size, plan.cut) or type(completed) is not bool):
        return None
    if (initial, resume, completed) == (1, 1, False):
        checkpoint = proof.get('resume_checkpoint')
        if 'rejection_reason' in proof and type(checkpoint) is str:
            return {
                'accepted': _Milestone.READY_DOWNLOAD_DEADLINE_RESUME_ACCEPTED,
                'headers': _Milestone.READY_DOWNLOAD_DEADLINE_RESUME_HEADERS,
                'flushed': _Milestone.READY_DOWNLOAD_DEADLINE_RESUME_FLUSHED,
            }.get(checkpoint, _Milestone.READY_DOWNLOAD_DEADLINE_RESUME_INCOMPLETE)
        return _Milestone.READY_DOWNLOAD_DEADLINE_RESUME_INCOMPLETE
    return {
        (0, 0, False): _Milestone.READY_DOWNLOAD_DEADLINE_NO_INITIAL,
        (1, 0, False): _Milestone.READY_DOWNLOAD_DEADLINE_INITIAL_ONLY,
        (1, 1, True): _Milestone.READY_DOWNLOAD_DEADLINE_SERVER_COMPLETE,
    }.get((initial, resume, completed))


def _classify_resume_floor(headers_at, started, deadline, proof_read_at, plan):
    # Finite clock bounds reject NaN, infinity and implausible timestamps
    # before doing arithmetic with any proof value.
    if (proof_read_at is None or not math.isfinite(proof_read_at) or not math.isfinite(started)
            or not started <= deadline <= proof_read_at
            or type(headers_at) not in (int, float) or not started <= headers_at <= proof_read_at):
        return None
    floor = headers_at + (plan.size - plan.cut) / plan.rate
    if floor > deadline:
        return _ResumeFloor.AFTER_DEADLINE
    if floor < deadline:
        return _ResumeFloor.BEFORE_DEADLINE
    return None


def _classify_resume_midpoint(midpoint, headers_at, deadline, proof_read_at, plan):
    # Called only after the headers floor has validated the shared-clock bounds.
    if type(midpoint) is not list or len(midpoint) != 2:
        return None
    released, offset = midpoint
    if (type(released) not in (int, float) or not headers_at < released <= proof_read_at
            or type(offset) is not int or not plan.cut < offset < plan.size):
        return None
    sent = offset - plan.cut
    chunk = paced_chunk_size(plan.rate)
    if sent % chunk or not 2 * (sent - chunk) < plan.size - plan.cut <= 2 * sent:
        return None
    if released + (sent // chunk) * math.ulp(released) < headers_at + sent / plan.rate:
        return None
    if released + (plan.size - offset) / MAX_RATE > deadline:
        return _ResumeFloor.MIDPOINT_CAP_AFTER_DEADLINE
    return None


def _wait_download_ready(proc,root,plan,home,bundle_id):
    global deadline_progress, resume_floor, midpoint_floor
    deadline_progress = resume_floor = midpoint_floor = None
    note_failure=_note_download_failure
    download_started=time.monotonic()
    download_deadline=download_started+plan.deadline_seconds
    progress = _DownloadPollProgress(plan.size, download_deadline)
    try:
        invoke('updater_download',deadline=download_deadline,note_failure=note_failure)
        state=wait_state(proc,{'ready_to_install','failed'},deadline=download_deadline,
                         note_failure=note_failure, observe_pending=progress.observe)
        status=state.get('state')
        if status!='ready_to_install':
            if status=='failed': note_failure(_Milestone.READY_DOWNLOAD_UPDATER_FAILED)
            raise RuntimeError('signed archive download failed')
        download_elapsed=time.monotonic()-download_started
        deadline_seconds=plan.deadline_seconds
        if not 120<download_elapsed<deadline_seconds:
            if download_elapsed<=120: note_failure(_Milestone.READY_DOWNLOAD_EARLY)
            elif download_elapsed>=deadline_seconds: note_failure(_Milestone.READY_DOWNLOAD_LATE)
            raise RuntimeError(f'throttled download elapsed outside expected bounds: {download_elapsed:.2f}s')
    except (RuntimeError, OSError, ValueError):
        # Read once for diagnostics only. A recorded rejection still wins.
        try:
            proof=diagnose_transfer_failure(root)
        except ProtocolError:
            note_failure(_Milestone.READY_DOWNLOAD_TRANSFER_REJECTED)
            raise
        if milestone is _Milestone.READY_DOWNLOAD_DEADLINE_NO_READY:
            refined=_deadline_snapshot_milestone(proof,plan)
            if refined is _Milestone.READY_DOWNLOAD_DEADLINE_RESUME_HEADERS:
                headers_at = proof.get(RESUME_HEADERS_MONOTONIC)
                proof_read_at = None
                if headers_at is not None and shared_monotonic_clock():
                    try:
                        proof_read_at = time.monotonic()
                    except (OSError, RuntimeError):
                        pass
                refined={
                    'resumed': _Milestone.READY_DOWNLOAD_DEADLINE_CLIENT_RESUMED,
                    'progress_early': _Milestone.READY_DOWNLOAD_DEADLINE_CLIENT_PROGRESS_EARLY,
                    'progress_late': _Milestone.READY_DOWNLOAD_DEADLINE_CLIENT_PROGRESS_LATE,
                    'backoff': _Milestone.READY_DOWNLOAD_DEADLINE_CLIENT_BACKOFF,
                    'complete': _Milestone.READY_DOWNLOAD_DEADLINE_CLIENT_COMPLETE,
                }.get(diagnose_client_resume(home,bundle_id,plan),refined)
                if refined is _Milestone.READY_DOWNLOAD_DEADLINE_CLIENT_PROGRESS_LATE:
                    resume_floor = _classify_resume_floor(headers_at, download_started, download_deadline,
                                                         proof_read_at, plan)
                    if resume_floor is not None:
                        midpoint_floor = _classify_resume_midpoint(proof.get(RESUME_MIDPOINT), headers_at,
                                                                   download_deadline, proof_read_at, plan)
            deadline_progress = progress.classify()
            if refined is not None:
                note_failure(refined)
        raise
    return state,download_elapsed
def wait_bridge(timeout=180):
    end=time.monotonic()+timeout
    while time.monotonic()<end:
        try: return invoke('updater_status',deadline=end)
        except (RuntimeError, OSError, ValueError): time.sleep(.25)
    raise RuntimeError('updater relaunch bridge timeout')
def stop_child(proc):
    if proc.poll() is None: proc.terminate()
    try: proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=10)


def stop_relaunched(pid, expected):
    # Signal only a PID previously attested by native state, and re-check its
    # executable before sending SIGTERM. ps may race a normal app exit.
    try:
        os.kill(pid,0)
        observed=subprocess.run(['ps','-ww','-p',str(pid),'-o','comm='],capture_output=True,text=True,timeout=10)
        if (observed.returncode!=0 or not observed.stdout.strip()
                or pathlib.Path(observed.stdout.strip()).resolve()!=expected):
            os.kill(pid,0)
            raise ProtocolError('cannot confirm ownership of relaunched app during cleanup')
        os.kill(pid,15)
        end=time.monotonic()+10
        while time.monotonic()<end:
            os.kill(pid,0)
            time.sleep(.1)
        os.kill(pid,0)
        raise ProtocolError('relaunched app did not exit during cleanup')
    except ProcessLookupError:
        pass


milestone=_Milestone.BUNDLE_SETUP
deadline_progress=resume_floor=midpoint_floor=None
proc=None
failed_before_cleanup=False
try:
    binary=executable(app)
    old=json.loads((root/'old.json').read_text())['version']; new=json.loads((root/'new.json').read_text())['version']
    if mode=='healthy':
        # Isolated, pristine starting app. Installation replaces only this copy.
        plan=healthy_plan(root)
        bundle_id=plistlib.loads((app/'Contents/Info.plist').read_bytes())['CFBundleIdentifier']
        # Resolve the fixture root, but let diagnostic opens reject a symlink at HOME itself.
        healthy_home=root.resolve()/'home'
        home=pathlib.Path(os.environ['HOME']).resolve()
        if home!=healthy_home.resolve(): raise RuntimeError('healthy app HOME is not isolated')
        logs=app_logs(home,bundle_id)
        if logs.exists(): raise RuntimeError('healthy app log directory is not pristine')
    elif mode=='tampered':
        milestone=_Milestone.TAMPER
        home=pathlib.Path(os.environ['HOME'])
        if (home.is_symlink() or home.resolve()!=root.resolve()/'tamper-home'
                or not home.is_dir() or any(home.iterdir())):
            raise ProtocolError('tamper app HOME is not isolated and pristine')
    milestone=_Milestone.FIRST_AUTHENTICATED_SETTINGS_REPLY
    proc=launch(old)
    wait_settings()
    if mode=='healthy':
        milestone=_Milestone.IDENTITY_DISCOVERY
        before=native_state()
        before_pid=before.get('process_id'); before_exe=before.get('executable_path')
        if type(before_pid) is not int or before_pid!=proc.pid or not before_exe or pathlib.Path(before_exe).resolve()!=binary:
            raise RuntimeError('pre-install bridge identity does not match the launched app')
        updated=api('PUT','/api/settings',{'theme':'classified_light','offline_mode':False,'auto_prefetch':False,'min_free_bytes':0})
        if not isinstance(updated,dict) or updated.get('theme')!='classified_light': raise RuntimeError('settings update failed')
        settings_before=api('GET','/api/settings')
        if settings_before.get('theme')!='classified_light': raise RuntimeError('settings fixture was not persisted')
        marker='updater-smoke-'+str(time.time_ns()); invoke('tab_new',{'url':'https://www.youtube.com/results?search_query='+marker})
        tabs_before=invoke('tabs_state'); matching=[t for t in (tabs_before.get('tabs') or []) if marker in json.dumps(t)]
        if not matching: raise RuntimeError('unique synthetic tab fixture failed')
        invoke('updater_check'); state=wait_state(proc,{'available','current','unavailable','failed'})
        if state.get('state')!='available': raise RuntimeError('signed update unavailable')
        milestone=_Milestone.READY_DOWNLOAD
        state,download_elapsed=_wait_download_ready(proc,root,plan,healthy_home,bundle_id)
        milestone=_Milestone.RESUME_PROOF
        transfer=verify_transfer(root,plan,settle_seconds=5)
        milestone=_Milestone.READY_OFFLINE_RETENTION
        ready=state
        if invoke('updater_check')!=ready or invoke('updater_status')!=ready:
            raise RuntimeError('checking again discarded the verified archive')
        if api('PUT','/api/settings',{'offline_mode':True}).get('offline_mode') is not True:
            raise RuntimeError('could not enable Offline mode for updater regression')
        if invoke('updater_check')!=ready:
            raise RuntimeError('Offline check discarded the verified archive')
        blocked=bridge('Muninn.invoke("updater_install").then(() => null, error => String(error))')
        if not isinstance(blocked,str) or 'offline mode' not in blocked or invoke('updater_status')!=ready:
            raise RuntimeError('Offline install must reject without discarding the verified archive')
        if api('PUT','/api/settings',{'offline_mode':False}).get('offline_mode') is not False:
            raise RuntimeError('could not reconnect for updater regression')
        # Do not download again: installation must consume the same verified bytes.
        milestone=_Milestone.INSTALL_EXIT
        accepted=schedule_install()
        if not isinstance(accepted,dict) or not accepted.get('scheduled'): raise RuntimeError('updater install was not scheduled')
        wait_install_exit(proc,probe_install_rejection)
        # Only the updater may relaunch. Require a fresh native state response and identity.
        milestone=_Milestone.RELAUNCH_RESPONSE
        after=wait_bridge(); after_state=native_state()
        milestone=_Milestone.RELAUNCH_IDENTITY
        after_pid=after_state.get('process_id'); after_exe=after_state.get('executable_path')
        expected_executable=str(executable(app))
        if type(after_pid) is not int or after_pid<=0 or after_pid==before_pid: raise RuntimeError('post-install process is not a fresh PID')
        if not after_exe or str(pathlib.Path(after_exe).resolve())!=expected_executable: raise RuntimeError('post-install executable does not match installed bundle')
        owned_pid=after_pid
        milestone=_Milestone.AUDIT_PERSISTENCE
        post_settings=api('GET','/api/settings'); post_tabs=invoke('tabs_state')
        tabs=post_tabs.get('tabs') if isinstance(post_tabs,dict) else None
        post_matching=[t for t in tabs if marker in json.dumps(t)] if isinstance(tabs,list) else []
        settings_ok=(isinstance(post_settings,dict) and
                     post_settings.get('theme')==settings_before.get('theme')=='classified_light')
        tabs_ok=(bool(post_matching) and isinstance(post_matching[0],dict) and
                 post_matching[0].get('url')==matching[0].get('url'))
        capture=root/AUDIT_CAPTURE
        capture_audit(logs,capture)
        stages=verify_audit(capture,plan)
        evidence={**transfer,**stages,'download_over_two_minutes':download_elapsed>120,
          'replacement_installed':plistlib.loads((app/'Contents/Info.plist').read_bytes()).get('CFBundleShortVersionString')==new,
          'restart_observed':bool(after),'restart_process_exited':proc.poll() is not None,
          'settings_persisted':settings_ok,'tabs_persisted':tabs_ok,
          'restart_identity':{'before_pid':before_pid,'after_pid':after_pid,'expected_executable':expected_executable,'actual_executable':str(pathlib.Path(after_exe).resolve())}}
        (root/'healthy-result.json').write_text(json.dumps(evidence,sort_keys=True)+'\n')
        failed=failed_flags(evidence,(*HEALTHY_FLAGS,*transfer,*stages))
        # The existing combined gate checks response truthiness only here.
        if 'restart_observed' in failed:
            milestone=_Milestone.RELAUNCH_RESPONSE
        if failed: raise ProtocolError('post_install_assertions_failed: '+', '.join(failed))
    elif mode=='tampered':
        milestone=_Milestone.TAMPER
        invoke('updater_check'); state=wait_state(proc,{'available','current','unavailable','failed'})
        if state.get('state')!='available': raise RuntimeError('tamper candidate was not offered as newer')
        invoke('updater_download'); state=wait_state(proc,{'failed','ready_to_install'})
        reason=state.get('reason')
        rejected=state.get('state')=='failed' and reason=='signature_verification_failed'
        try:
            settings=api('GET','/api/settings')
            # Tamper mode starts with the app's existing settings; unlike the
            # healthy fixture, it never sets a particular theme.  Usability is
            # a valid live settings response, not equality to that fixture.
            usable=valid_settings(settings) and proc.poll() is None
        except (RuntimeError,OSError,ValueError):
            settings=None
            usable=False
        evidence={'native_app':proc.poll() is None,'tamper_rejected':rejected,'tamper_status':state,'old_version_retained':plistlib.loads((app/'Contents/Info.plist').read_bytes()).get('CFBundleShortVersionString')==old,'app_usable':usable}
        (root/'tampered-result.json').write_text(json.dumps(evidence,sort_keys=True)+'\n')
        failed=[name for name,passed in (('native_app',evidence['native_app']),('signature_rejected',rejected),('old_version_retained',evidence['old_version_retained']),('app_usable',usable)) if not passed]
        if failed: raise RuntimeError('tamper rejection assertions failed: '+', '.join(failed))
    else: raise RuntimeError('mode must be healthy or tampered')
except BaseException as error:
    failed_before_cleanup=True
    _record_failure(root, milestone, deadline_progress, resume_floor, midpoint_floor)
    # Keep the existing ProtocolError handling for the running app only.
    if proc is not None and isinstance(error, ProtocolError):
        raise SystemExit(f'FAIL: {error}') from None
    raise
finally:
    try:
        if proc is not None:
            stop_child(proc)
        if locals().get('owned_pid') is not None:
            stop_relaunched(owned_pid, pathlib.Path(expected_executable))
    except BaseException:
        # Do not let a secondary cleanup failure mask the terminal failure.
        if not failed_before_cleanup:
            _record_failure(root, _Milestone.CLEANUP)
            raise SystemExit('FAIL: native updater app cleanup failed') from None
