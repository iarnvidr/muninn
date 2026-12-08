#!/usr/bin/env python3
"""Exercise the registered updater and application APIs in a real native app."""
import json, os, pathlib, plistlib, subprocess, sys, time

from smoke_protocol import AUDIT_CAPTURE, app_logs, capture_audit, healthy_plan, verify_audit, verify_transfer

mode, root_arg, app_arg = sys.argv[1:]
root, app = pathlib.Path(root_arg), pathlib.Path(app_arg)
def executable(bundle):
    info=plistlib.loads((bundle/'Contents/Info.plist').read_bytes())
    return (bundle/'Contents/MacOS'/info['CFBundleExecutable']).resolve()
binary=executable(app)

def bridge(expression, deadline=None):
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
                    pass  # The native eval bridge writes the response directly.
                else:
                    if isinstance(value,dict) and value.get('error'):
                        raise RuntimeError(f'native E2E command failed: {value["error"]}')
                    return value
            time.sleep(max(0,min(.1,end-time.monotonic())))
        raise RuntimeError('native E2E bridge timed out')
    finally:
        (d/(ident+'.cmd.json')).unlink(missing_ok=True); result.unlink(missing_ok=True)
def invoke(name,args=None,deadline=None): return bridge(f'Muninn.invoke({json.dumps(name)},{json.dumps(args or {})})',deadline)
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
    return bridge('(() => { setTimeout(() => { Muninn.invoke("updater_install").catch(error => { window.__updaterSmokeInstallError = String(error); }); }, 150); return {scheduled:true}; })()')
def api(method,path,body=None):
    args=f'{json.dumps(method)},{json.dumps(path)}'
    if body is not None: args+=','+json.dumps(body)
    return bridge(f'Muninn.api({args})')
def valid_settings(value):
    return isinstance(value,dict) and isinstance(value.get('theme'),str) and bool(value['theme'])
def wait_settings(timeout=90):
    end=time.monotonic()+timeout; last=None
    while time.monotonic()<end:
        try:
            last=api('GET','/api/settings')
            if valid_settings(last): return last
        except (RuntimeError,OSError,ValueError) as error: last=str(error)
        time.sleep(.25)
    raise RuntimeError(f'application settings API did not become ready: {last}')
def launch(version):
    env=os.environ.copy(); env['MUNINN_UPDATER_SMOKE_CURRENT_VERSION']=version
    return subprocess.Popen([str(binary),'--native-ui-smoke','--updater-smoke'],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
def wait_state(proc,wanted,deadline=None):
    end=deadline if deadline is not None else time.monotonic()+180
    state=None
    while time.monotonic()<end:
        if proc.poll() is not None: raise RuntimeError('native app exited prematurely')
        state=invoke('updater_status',deadline=end)
        if state.get('state') in wanted: return state
        time.sleep(max(0,min(.25,end-time.monotonic())))
    raise RuntimeError(f'updater status timeout; last state {state}')
def wait_bridge(timeout=180):
    end=time.monotonic()+timeout; last=None
    while time.monotonic()<end:
        try: last=invoke('updater_status',deadline=end); return last
        except (RuntimeError, OSError, ValueError): time.sleep(.25)
    raise RuntimeError(f'updater relaunch bridge timeout; last response {last}')
old=json.loads((root/'old.json').read_text())['version']; new=json.loads((root/'new.json').read_text())['version']
if mode=='healthy':
    # Isolated, pristine starting app. Installation replaces only this copy.
    plan=healthy_plan(root)
    bundle_id=plistlib.loads((app/'Contents/Info.plist').read_bytes())['CFBundleIdentifier']
    home=pathlib.Path(os.environ['HOME']).resolve()
    if home!=(root/'home').resolve(): raise RuntimeError('healthy app HOME is not isolated')
    logs=app_logs(home,bundle_id)
    if logs.exists(): raise RuntimeError('healthy app log directory is not pristine')
proc=launch(old)
try:
    wait_settings()
    if mode=='healthy':
        before=native_state()
        before_pid=before.get('process_id'); before_exe=before.get('executable_path')
        if type(before_pid) is not int or before_pid!=proc.pid or not before_exe or pathlib.Path(before_exe).resolve()!=binary:
            raise RuntimeError('pre-install bridge identity does not match the launched app')
        updated=api('PUT','/api/settings',{'theme':'classified_light','offline_mode':False,'auto_prefetch':False,'min_free_bytes':0})
        if not isinstance(updated,dict) or updated.get('theme')!='classified_light': raise RuntimeError(f'settings update failed: {updated}')
        settings_before=api('GET','/api/settings')
        if settings_before.get('theme')!='classified_light': raise RuntimeError(f'settings fixture was not persisted: {settings_before}')
        marker='updater-smoke-'+str(time.time_ns()); invoke('tab_new',{'url':'https://www.youtube.com/results?search_query='+marker})
        tabs_before=invoke('tabs_state'); matching=[t for t in (tabs_before.get('tabs') or []) if marker in json.dumps(t)]
        if not matching: raise RuntimeError('unique synthetic tab fixture failed')
        invoke('updater_check'); state=wait_state(proc,{'available','current','unavailable','failed'})
        if state.get('state')!='available': raise RuntimeError(f'signed update unavailable: {state}')
        download_started=time.monotonic()
        download_deadline=download_started+plan.deadline_seconds
        invoke('updater_download',deadline=download_deadline)
        state=wait_state(proc,{'ready_to_install','failed'},deadline=download_deadline)
        if state.get('state')!='ready_to_install': raise RuntimeError(f'signed archive download failed: {state}')
        download_elapsed=time.monotonic()-download_started
        if not 120<download_elapsed<plan.deadline_seconds:
            raise RuntimeError(f'throttled download elapsed outside expected bounds: {download_elapsed:.2f}s')
        transfer=verify_transfer(root,plan,settle_seconds=5)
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
        accepted=schedule_install()
        if not isinstance(accepted,dict) or not accepted.get('scheduled'): raise RuntimeError(f'updater install was not scheduled: {accepted}')
        try: proc.wait(timeout=120)
        except subprocess.TimeoutExpired: raise RuntimeError('updater install did not restart/exit within 120 seconds')
        # Only the updater may relaunch. Require a fresh native state response and identity.
        after=wait_bridge(); after_state=native_state()
        after_pid=after_state.get('process_id'); after_exe=after_state.get('executable_path')
        expected_executable=str(executable(app))
        if type(after_pid) is not int or after_pid<=0 or after_pid==before_pid: raise RuntimeError(f'post-install process is not a fresh PID: {after_state}')
        if not after_exe or str(pathlib.Path(after_exe).resolve())!=expected_executable: raise RuntimeError(f'post-install executable does not match installed bundle: {after_state}')
        owned_pid=after_pid
        post_settings=api('GET','/api/settings'); post_tabs=invoke('tabs_state')
        post_matching=[t for t in (post_tabs.get('tabs') or []) if marker in json.dumps(t)]
        settings_ok=post_settings.get('theme')==settings_before.get('theme') and post_settings.get('theme')=='classified_light'
        tabs_ok=bool(post_matching) and post_matching[0].get('url')==matching[0].get('url')
        capture=root/AUDIT_CAPTURE
        capture_audit(logs,capture)
        stages=verify_audit(capture,plan)
        evidence={**transfer,**stages,'download_over_two_minutes':download_elapsed>120,
          'replacement_installed':plistlib.loads((app/'Contents/Info.plist').read_bytes()).get('CFBundleShortVersionString')==new,
          'restart_observed':bool(after),'restart_process_exited':proc.poll() is not None,
          'settings_persisted':settings_ok,'tabs_persisted':tabs_ok,
          'restart_identity':{'before_pid':before_pid,'after_pid':after_pid,'expected_executable':expected_executable,'actual_executable':str(pathlib.Path(after_exe).resolve())}}
        (root/'healthy-result.json').write_text(json.dumps(evidence,sort_keys=True)+'\n')
        if not all(passed for key,passed in evidence.items() if key!='restart_identity'):
            raise RuntimeError('post-install assertions failed')
    elif mode=='tampered':
        invoke('updater_check'); state=wait_state(proc,{'available','current','unavailable','failed'})
        if state.get('state')!='available': raise RuntimeError(f'tamper candidate was not offered as newer: {state}')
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
finally:
    # Relaunch is owned only after native state attests its executable identity.
    # Never signal an unverified PID (or a PID reused by an unrelated process).
    if locals().get('owned_pid') is not None:
        try:
            observed=subprocess.run(['ps','-p',str(owned_pid),'-o','comm='],capture_output=True,text=True,check=True).stdout.strip()
            expected=executable(app)
            if pathlib.Path(observed).resolve()==expected.resolve():
                os.kill(owned_pid,15)
                end=time.monotonic()+10
                while time.monotonic()<end and subprocess.run(['kill','-0',str(owned_pid)],capture_output=True).returncode==0: time.sleep(.1)
        except (OSError,ValueError,subprocess.CalledProcessError): pass
    if proc.poll() is None: proc.terminate()
    try: proc.wait(timeout=10)
    except subprocess.TimeoutExpired: proc.kill()
