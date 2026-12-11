"""Host-independent checks for updater evidence contract and fail-closed negatives."""
import ast,copy,hashlib,io,json,math,os,pathlib,plistlib,re,shutil,subprocess,sys,tempfile,threading,unittest
from contextlib import contextmanager
from enum import Enum
from http.client import HTTPConnection, IncompleteRead
from types import SimpleNamespace
from unittest.mock import Mock, patch

from smoke_protocol import (AUDIT_CAPTURE, ProtocolError, app_logs, capture_audit,
                            diagnose_client_resume, diagnose_transfer_failure, failed_flags, read_transfer,
                            verify_audit, verify_tamper_transfer, verify_transfer, wait_install_exit)
from throttle_server import (ARCHIVE, ETAG, MAX_ARCHIVE_BYTES, MAX_RATE, RESUME_HEADERS_MONOTONIC,
                             RESUME_MIDPOINT, TAMPER_PROOF, TRANSFER_PROOF, Handler, SmokeServer,
                             TransferPlan, atomic_json,
                             paced_chunk_size, send_paced)

HERE=pathlib.Path(__file__).resolve().parent
BASE_H=dict.fromkeys(('strict_resume_completed','retry_observed','resume_206_observed',
 'signature_accepted','ready_to_install_observed','install_started','install_signature_verified',
 'install_completed','restart_requested','download_over_two_minutes','replacement_installed',
 'restart_observed','restart_process_exited','settings_persisted','tabs_persisted'),True)
BASE_H['restart_identity']={'before_pid':101,'after_pid':202,'expected_executable':'/tmp/Muninn.app/Contents/MacOS/muninn','actual_executable':'/tmp/Muninn.app/Contents/MacOS/muninn'}
BASE_T={'native_app':True,'tamper_rejected':True,'tamper_status':{'state':'failed','reason':'signature_verification_failed'},'old_version_retained':True,'app_usable':True}
PAYLOAD=b'the synthetic archive'
ALTERED=b'alt'+PAYLOAD[3:]
BUNDLE_ID='io.github.iarnvidr.muninn'
TAMPER_FLAGS=dict.fromkeys(('tamper_full_altered_body_served','tamper_native_full_download',
                          'tamper_signature_failure_audited','tamper_terminal_failure_without_ready_or_install'),True)

def make_feed(root):
 for folder, payload in [('new',PAYLOAD),('feed',ALTERED)]:
  (root/folder).mkdir()
  (root/folder/ARCHIVE).write_bytes(payload)
 (root/'new.json').write_text(json.dumps({'version':'0.2.14-smoke.2','signature':'fixture'}))

def audit_events(plan):
 def event(stage, operation='download', **fields):
  return {'event':'updater.'+stage,'data':{
   'generation':2 if operation=='download' else 3,'operation':operation,**fields}}
 partial={'downloaded':plan.cut,'content_length':plan.size}
 return [event('download_started'),event('download_attempt',attempt=1,range_requested=False,downloaded=0),
         event('download_response',attempt=1,mode='fresh',downloaded=0,content_length=plan.size),
         event('download_attempt_failed',attempt=1,reason='network_error',**partial),
         event('download_retrying',attempt=1,reason='network_error',retain_partial=True,**partial),
         event('download_attempt',attempt=2,range_requested=True,**partial),
         event('download_response',attempt=2,mode='resumed',**partial),
         event('download_completed',downloaded=plan.size),event('verification_succeeded'),event('ready_to_install'),
         event('install_started','install'),event('verification_succeeded','install'),
         event('install_completed','install',restart_requested=True)]

def tamper_audit_events():
 def event(stage, **fields):
  return {'event':'updater.'+stage,'data':{'generation':2,'operation':'download',**fields}}
 reason='signature_verification_failed'
 return [event('check_started',generation=1,operation='check'),
         event('download_started'),event('manifest_check_started'),event('manifest_check_completed'),
         event('download_attempt',attempt=1,range_requested=False,downloaded=0),
         event('download_response',attempt=1,mode='fresh',downloaded=0,content_length=len(ALTERED)),
         event('download_completed',downloaded=len(ALTERED)),
         event('verification_failed',reason=reason),event('download_failed',reason=reason)]


def make_tamper_evidence(root):
 contents=root/'tampered/Muninn.app/Contents'
 contents.mkdir(parents=True)
 (contents/'Info.plist').write_bytes(plistlib.dumps({'CFBundleIdentifier':BUNDLE_ID}))
 logs=app_logs(root/'tamper-home',BUNDLE_ID)
 logs.mkdir(parents=True)
 events=tamper_audit_events()
 write_jsonl(logs/'muninn.previous.jsonl',events[:-2])
 write_jsonl(logs/'muninn.jsonl',events[-2:])
 (root/TAMPER_PROOF).write_text(json.dumps({'requests':1,'completed':True,'bytes_sent':len(ALTERED),
                                           'sha256':hashlib.sha256(ALTERED).hexdigest()}))
 return logs


def attempt2_retry(plan, downloaded, reason='no_bytes_timeout', retain_partial=True):
 fields={'operation':'download','generation':2,'attempt':2,'reason':reason,
         'downloaded':downloaded,'content_length':plan.size}
 return ({'event':'updater.download_attempt_failed','data':{**fields,'http_status':None}},
         {'event':'updater.download_retrying','data':{
          **fields,'max_attempts':4,'delay_ms':4000,'retain_partial':retain_partial}})


def write_jsonl(path, events):
 path.write_text(''.join(json.dumps(event)+'\n' for event in events))

def run(root): return subprocess.run([sys.executable,str(HERE/'verify_evidence.py'),str(root)],capture_output=True)


class FailureAnnotationContract(unittest.TestCase):
 @classmethod
 def setUpClass(cls):
  cls.tree=ast.parse((HERE/'driver.py').read_text())
  cls.wrapper=(HERE/'run-macos.sh').read_text()

 def test_wrapper_accepts_only_the_driver_enum(self):
  enum=next(n for n in self.tree.body if isinstance(n,ast.ClassDef) and n.name=='_Milestone')
  values={ast.literal_eval(n.value) for n in enum.body if isinstance(n,ast.Assign)}
  [patterns]=re.findall(r'case "\$child_milestone" in\n\s*([^)]*)\)',self.wrapper)
  self.assertEqual(set(re.sub(r'\\\n\s*','',patterns).split('|')),values)
  self.assertTrue(all(re.fullmatch(r'[a-z_]+',value) for value in values))
  cap=int(re.search(r"read -r -d '' -n (\d+) child_milestone",self.wrapper)[1])
  for value in values:
   # The wrapper requires EOF before the read cap, including the newline.
   self.assertLess(len(value.encode('ascii')+b'\n'),cap)

 def test_only_outer_exit_handler_emits_and_only_on_failure(self):
  sources=[self.wrapper]+[p.read_text() for p in HERE.glob('*.py') if not p.name.startswith('test_')]
  self.assertEqual(sum(text.count('::error') for text in sources),1)
  self.assertIn('if (( rc != 0 )); then\n'
                '    (printf \'::error title=Native signed updater smoke::%s\\n\' "$milestone") 2>/dev/null || :\n'
                '  fi\n  exit "$rc"\n}\ntrap cleanup EXIT',self.wrapper)

 def test_first_terminal_marker_wins(self):
  # Load just the enum and writer, without starting the driver.
  declarations=[node for node in self.tree.body if isinstance(node,(ast.ClassDef,ast.FunctionDef))
                and node.name in ('_Milestone','_record_failure')]
  scope={'Enum':Enum}
  exec(compile(ast.Module(body=declarations,type_ignores=[]),'driver.py','exec'),scope)
  record, milestone=scope['_record_failure'], scope['_Milestone']
  with tempfile.TemporaryDirectory() as d:
   root=pathlib.Path(d)
   record(root,milestone.INSTALL_EXIT)
   record(root,milestone.CLEANUP)
   self.assertEqual((root/'.failure-milestone').read_bytes(),b'install_exit\n')
   record(root/'missing',milestone.INSTALL_EXIT)  # Best effort; must not raise.

 def test_marker_is_exclusive_and_written_only_in_terminal_handlers(self):
  def writes(node):
   return {id(n) for n in ast.walk(node) if isinstance(n,ast.Call)
           and isinstance(n.func,ast.Name) and n.func.id=='_record_failure'}
  terminal=[n for n in ast.walk(self.tree) if isinstance(n,ast.ExceptHandler)
            and isinstance(n.type,ast.Name) and n.type.id=='BaseException']
  self.assertEqual(len(writes(self.tree)),2)
  self.assertEqual(writes(self.tree),set().union(*(writes(n) for n in terminal)))
  record=next(n for n in self.tree.body if isinstance(n,ast.FunctionDef) and n.name=='_record_failure')
  [opened]=[n for n in ast.walk(record) if isinstance(n,ast.Call)
            and isinstance(n.func,ast.Attribute) and n.func.attr=='open']
  self.assertEqual(ast.literal_eval(opened.args[0]),'x')

 @unittest.skipUnless(shutil.which('bash'),'bash is unavailable')
 def test_exit_trap_preserves_status_and_sanitizes_marker(self):
  # Exercise only the wrapper's exit handler, not any native smoke command.
  handler=self.wrapper.split('\ntrap cleanup EXIT\n',1)[0]+'\ntrap cleanup EXIT\n'
  for marker,rc,cleanup_rc,label,closed_stdout in (
      (b'resume_proof\n',2,0,'resume_proof',False),
      (b'install_exit\n',143,9,'install_exit',False),
      (b'install_exit\n',143,9,'install_exit',True),
      (None,2,0,'healthy_driver',False),
      (b'RESUME_PROOF\n',2,0,'healthy_driver',False),
      (b'resume_proof\n::error::private\n',2,0,'healthy_driver',False),
      (b'resume_proof\n\x00private',2,0,'healthy_driver',False),
      (b'resume_proof\n'+b'x'*64,2,0,'healthy_driver',False),
      (b'resume_proof',2,0,'healthy_driver',False),
      (b'resume_proof\n',0,0,None,False),
      (b'resume_proof\n',0,9,'cleanup',False),
  ):
   with self.subTest(marker=marker,rc=rc,cleanup_rc=cleanup_rc,closed_stdout=closed_stdout), tempfile.TemporaryDirectory() as d:
    path=pathlib.Path(d)/'.failure-milestone'
    if marker is not None: path.write_bytes(marker)
    script=handler+'''TMP=$1
milestone=healthy_driver
driver_active=1
MUNINN_UPDATER_SMOKE_KEEP=0
shopt -s nocasematch
fixture_cleanup_rc=$3
rm() { command rm -f "$TMP/.failure-milestone"; return "$fixture_cleanup_rc"; }
exit "$2"
'''
    args=['bash','-c',script,'fixture',d,str(rc),str(cleanup_rc)]
    if closed_stdout:
     # Close the only reader before starting Bash so the write cannot race it.
     reader,writer=os.pipe()
     os.close(reader)
     try:
      result=subprocess.run(args,stdout=writer,stderr=subprocess.PIPE)
     finally:
      os.close(writer)
    else:
     result=subprocess.run(args,capture_output=True)
     expected=(b'PASS: native updater smoke; boolean-only evidence generated\n' if label is None
               else f'::error title=Native signed updater smoke::{label}\n'.encode())
     self.assertEqual(result.stdout,expected)
    self.assertEqual(result.stderr,b'')
    self.assertEqual(result.returncode,rc or cleanup_rc)
    self.assertFalse(path.exists())


class PacingClock:
 def __init__(self, oversleeps=()):
  self.now=0
  self.oversleeps=iter(oversleeps)

 def monotonic(self): return self.now

 def sleep(self, delay): self.now+=delay+next(self.oversleeps,0)


class PacingProtocol(unittest.TestCase):
 def send(self, clock, data, rate, *, read_cost=0, write_cost=0, flush_costs=(), headers_cost=0):
  archive=io.BytesIO(data)
  writes=[]
  flush_costs=iter(flush_costs)
  def read(size):
   clock.now+=read_cost
   return archive.read(size)
  def write(chunk):
   writes.append((clock.now,chunk))
   clock.now+=write_cost
   return len(chunk)
  def flush(): clock.now+=next(flush_costs,0)
  started=clock.monotonic()
  clock.now+=headers_cost
  with patch('throttle_server.time',clock):
   send_paced(SimpleNamespace(read=read),SimpleNamespace(write=write,flush=flush),
              len(data),rate,started=started)
  return writes

 def test_service_cost_is_charged_and_first_and_final_writes_are_paced(self):
  data=b'a'*16+b'b'*16+b'c'*5
  writes=self.send(PacingClock(),data,8,
                   read_cost=.0625,write_cost=.03125,flush_costs=(.015625,)*3)
  self.assertEqual(writes,[(2,b'a'*16),(4,b'b'*16),(4.625,b'c'*5)])

 def test_oversleep_recovers_on_nominal_schedule_without_bursting(self):
  writes=self.send(PacingClock(oversleeps=(1.5,)),b'x'*900_000,150_000)
  self.assertEqual([at for at,_ in writes],[3.5,4.5,6])

 def test_capped_wakeup_budget_and_header_work(self):
  data=b'x'*1_237_500
  for cost,expected in ((.25,[2,4,4.125]),(2.5,[2.5,4.5,4.625])):
   with self.subTest(cost=cost):
    writes=self.send(PacingClock(),data,MAX_RATE,headers_cost=cost)
    self.assertEqual([at for at,_ in writes],expected)
  costs=(.03125,)*10
  with patch('throttle_server.paced_chunk_size',return_value=150_000):
   old=self.send(PacingClock(oversleeps=costs),data,MAX_RATE)
  new=self.send(PacingClock(oversleeps=costs),data,MAX_RATE)
  self.assertEqual((len(old),len(new)),(9,3))
  self.assertAlmostEqual(old[-1][0]-new[-1][0],6*.03125)

 def test_short_first_write_at_cap_charges_only_its_bytes(self):
  clock=PacingClock(); clock.now=10
  writes=self.send(clock,b'x'*37_500,MAX_RATE)
  self.assertEqual([(at,len(chunk)) for at,chunk in writes],[(10.125,37_500)])

 def test_stalled_release_at_cap_including_short_tail(self):
  # Both the full chunk and the short tail must wait from the prior flush.
  writes=self.send(PacingClock(),b'x'*1_237_500,MAX_RATE,flush_costs=(1,.25))
  self.assertEqual([(at,len(chunk)) for at,chunk in writes],
                   [(2,600_000),(5,600_000),(5.375,37_500)])

 def test_resume_starts_a_fresh_schedule_without_retry_credit(self):
  clock=PacingClock()
  plan=TransferPlan(1040)
  initial=self.send(clock,b'x'*plan.cut,plan.rate)
  self.assertEqual((initial[0][0],initial[-1][0]),(2,65))
  clock.now+=100
  resumed=self.send(clock,b'x'*(plan.size-plan.cut),plan.rate)
  self.assertEqual((resumed[0][0],resumed[-1][0]),(167,230))


 def test_resumed_midpoint_reuses_first_crossing_release(self):
  for rate,size in ((MAX_RATE,1_600_000),(20_000,170_000)):
   with self.subTest(rate=rate):
    def run(observe):
     clock=PacingClock(); out=io.BytesIO(); observed=[]
     def note(released,sent):
      self.assertEqual((released,sent),(clock.monotonic(),out.tell()))
      observed.append(sent)
     with patch('throttle_server.time',clock):
      send_paced(io.BytesIO(bytes(size)),out,size,rate,started=clock.monotonic(),on_midpoint=note if observe else None)
     return clock.monotonic(),len(out.getvalue()),observed
    end,written,_=run(False)
    mid=(size+1)//2; chunk=paced_chunk_size(rate)
    self.assertEqual(run(True),(end,written,[((mid+chunk-1)//chunk)*chunk]))


class TransportProtocol(unittest.TestCase):
 @contextmanager
 def feed(self, *, shared_clock=False):
  with tempfile.TemporaryDirectory() as directory:
   root=pathlib.Path(directory); make_feed(root)
   with SmokeServer(('127.0.0.1',0),root) as server, \
        patch('throttle_server.time',PacingClock()), \
        patch('throttle_server.shared_monotonic_clock',return_value=shared_clock):
    thread=threading.Thread(target=server.serve_forever,kwargs={'poll_interval':.01},daemon=True); thread.start()
    try: yield root,server.server_port,server.plan
    finally: server.shutdown(); thread.join()

 def request(self,port,path,headers=None,method='GET'):
  conn=HTTPConnection('127.0.0.1',port,timeout=3)
  try:
   conn.request(method,path,headers=headers or {})
   response=conn.getresponse(); truncated=False
   try: body=response.read()
   except IncompleteRead as error: body=error.partial; truncated=True
   return response,body,truncated
  finally: conn.close()

 def test_rate_and_deadline_scale_to_actual_size(self):
  for size in (2,1_000_000,39_000_000,100_000_000,MAX_ARCHIVE_BYTES):
   with self.subTest(size=size):
    p=TransferPlan(size)
    self.assertTrue(0<p.cut<size)
    self.assertLessEqual(p.rate,300_000)
    self.assertAlmostEqual(size/p.rate,max(130,size/300_000))
    self.assertGreaterEqual(p.deadline_seconds-size/p.rate,60)
    self.assertLess(p.deadline_seconds,960)
  for bad in (0,1,MAX_ARCHIVE_BYTES+1):
   with self.assertRaises(ValueError): TransferPlan(bad)

 def test_strict_resume_and_no_extra_request(self):
  for shared_clock in (False,True):
   with self.subTest(shared_clock=shared_clock):
    self.strict_resume_and_no_extra_request(shared_clock)

 def strict_resume_and_no_extra_request(self,shared_clock):
  with self.feed(shared_clock=shared_clock) as (root,port,plan):
   path='/'+ARCHIVE; proof=root/TRANSFER_PROOF
   self.assertEqual(read_transfer(root),{'size':plan.size,'cut':plan.cut,
                    'initial_requests':0,'resume_requests':0,'completed':False,'rejected':False,
                    'rejection_reason':None})
   response,body,truncated=self.request(port,path)
   self.assertEqual((response.status,body,truncated),(200,PAYLOAD[:plan.cut],True))
   self.assertEqual(response.getheader('ETag'),ETAG)
   self.assertFalse(json.loads(proof.read_text())['completed'])
   headers={'Range':f'bytes={plan.cut}-','If-Range':ETAG}
   checkpoints=[]
   def publish(dest,snapshot):
    if 'resume_checkpoint' in snapshot:
     self.assertFalse(snapshot['completed'])
     checkpoints.append(snapshot.copy())
    atomic_json(dest,snapshot)
   # Observe the proof from inside the paced body send, before completion.
   def verify_before_send(*args, **kwargs):
    self.assertEqual(read_transfer(root)['resume_checkpoint'],'headers')
    send_paced(*args, **kwargs)
    self.assertEqual(read_transfer(root)['resume_checkpoint'],'headers')
   with patch('throttle_server.send_paced',side_effect=verify_before_send), \
        patch('throttle_server.atomic_json',side_effect=publish):
    response,body,truncated=self.request(port,path,headers)
    self.assertEqual((response.status,body,truncated),(206,PAYLOAD[plan.cut:],False))
    self.assertEqual(response.getheader('Content-Range'),f'bytes {plan.cut}-{plan.size-1}/{plan.size}')
    # The next request is serialized after the resume proof is written.
    self.request(port,'/latest.json')
   expected=['accepted','headers','headers','flushed'] if shared_clock else ['accepted','headers','flushed']
   self.assertEqual([item['resume_checkpoint'] for item in checkpoints],expected)
   if shared_clock:
    first,midpoint=checkpoints[1:3]
    headers_at=first[RESUME_HEADERS_MONOTONIC]
    self.assertAlmostEqual(headers_at,plan.cut/plan.rate)
    self.assertNotIn(RESUME_MIDPOINT,first)
    self.assertEqual(midpoint[RESUME_HEADERS_MONOTONIC],headers_at)
    released,offset=midpoint[RESUME_MIDPOINT]
    sent=(plan.size-plan.cut+1)//2
    self.assertEqual(offset,plan.cut+sent)
    self.assertAlmostEqual(released,headers_at+sent/plan.rate)
   else:
    self.assertNotIn(RESUME_HEADERS_MONOTONIC,checkpoints[1])
    self.assertNotIn(RESUME_MIDPOINT,checkpoints[1])
   self.assertEqual(json.loads(proof.read_text()),{'size':plan.size,'cut':plan.cut,
                    'initial_requests':1,'resume_requests':1,'completed':True,'rejected':False,
                    'rejection_reason':None})
   self.assertEqual(self.request(port,path,headers)[0].status,409)
   self.assertEqual(json.loads(proof.read_text())['rejection_reason'],'extra_request')
   with self.assertRaisesRegex(ProtocolError,'^transfer_rejected: extra_request$'):
    verify_transfer(root,plan)

 def test_checkpoint_write_errors_keep_previous_proof_and_do_not_reject(self):
  with self.feed() as (root,port,plan):
   path='/'+ARCHIVE; failed=[]
   self.request(port,path)
   def publish(dest,snapshot):
    stage=snapshot.get('resume_checkpoint')
    if stage in ('headers','flushed'):
     self.assertEqual(read_transfer(root)['resume_checkpoint'],'accepted')
     failed.append(stage)
     raise OSError('private diagnostic write error')
    atomic_json(dest,snapshot)
   with patch('throttle_server.atomic_json',side_effect=publish):
    response,body,truncated=self.request(port,path,{'Range':f'bytes={plan.cut}-','If-Range':ETAG})
    self.request(port,'/latest.json')  # Serialize after publication of completion.
   self.assertEqual((response.status,body,truncated),(206,PAYLOAD[plan.cut:],False))
   self.assertEqual(failed,['headers','flushed'])
   self.assertEqual(verify_transfer(root,plan),{'strict_resume_completed':True})

 def test_wrong_resume_invalidates_run_and_rejects_fallback(self):
  private_validator='https://example.invalid/private-validator'
  for offset_delta,validator,code,reason in [
   (None,None,409,'missing_resume_range'),(1,ETAG,416,'wrong_resume_offset'),
   (0,private_validator,412,'wrong_resume_validator'),(0,None,412,'wrong_resume_validator'),
  ]:
   with self.subTest(offset_delta=offset_delta,validator=validator), self.feed() as (root,port,plan):
    path='/'+ARCHIVE
    self.request(port,path)
    headers={} if offset_delta is None else {'Range':f'bytes={plan.cut+offset_delta}-'}
    if validator is not None: headers['If-Range']=validator
    self.assertEqual(self.request(port,path,headers)[0].status,code)
    self.assertEqual(self.request(port,path)[0].status,409)
    proof=json.loads((root/TRANSFER_PROOF).read_text())
    self.assertTrue(proof['rejected']); self.assertFalse(proof['completed'])
    self.assertEqual(proof['resume_requests'],0)
    self.assertEqual(proof['rejection_reason'],reason)
    self.assertNotIn(private_validator,json.dumps(proof))
    with self.assertRaisesRegex(ProtocolError,f'^transfer_rejected: {reason}$'):
     verify_transfer(root,plan)

 def test_bad_initial_request_cannot_be_followed_by_a_fresh_download(self):
  with self.feed() as (root,port,plan):
   path='/'+ARCHIVE
   self.assertEqual(self.request(port,path,{'Range':f'bytes={plan.cut}-','If-Range':ETAG})[0].status,400)
   self.assertEqual(self.request(port,path)[0].status,409)
   self.assertEqual(json.loads((root/TRANSFER_PROOF).read_text())['rejection_reason'],'unexpected_initial_headers')

 def test_non_get_archive_request_invalidates_transfer(self):
  with self.feed() as (root,port,_):
   path='/'+ARCHIVE
   self.assertEqual(self.request(port,path,method='HEAD')[0].status,405)
   self.assertEqual(self.request(port,path)[0].status,409)
   proof=json.loads((root/TRANSFER_PROOF).read_text())
   self.assertTrue(proof['rejected'])
   self.assertEqual(proof['rejection_reason'],'unexpected_method')

 def test_duplicate_resume_headers_are_rejected(self):
  for repeated in ('Range','If-Range'):
   with self.subTest(repeated=repeated), self.feed() as (root,port,plan):
    path='/'+ARCHIVE; self.request(port,path)
    headers={'Range':f'bytes={plan.cut}-','If-Range':ETAG}
    conn=HTTPConnection('127.0.0.1',port,timeout=3)
    try:
     conn.putrequest('GET',path)
     for key,value in headers.items(): conn.putheader(key,value)
     conn.putheader(repeated,headers[repeated]); conn.endheaders()
     response=conn.getresponse()
     self.assertEqual(response.status,416 if repeated=='Range' else 412)
     response.read()
    finally: conn.close()
    self.assertTrue(json.loads((root/TRANSFER_PROOF).read_text())['rejected'])

 def test_failed_resume_write_never_marks_completion(self):
  with self.feed() as (root,port,plan):
   path='/'+ARCHIVE
   self.request(port,path)
   with patch('throttle_server.send_paced',side_effect=BrokenPipeError('private write details')), \
        patch.object(SmokeServer,'record_resume_checkpoint',autospec=True,
                     side_effect=SmokeServer.record_resume_checkpoint) as checkpoints:
    self.assertTrue(self.request(port,path,{'Range':f'bytes={plan.cut}-','If-Range':ETAG})[2])
    self.request(port,'/latest.json')
   self.assertEqual([call.args[1] for call in checkpoints.call_args_list],['headers'])
   self.assertEqual(self.request(port,path)[0].status,409)
   proof=json.loads((root/TRANSFER_PROOF).read_text())
   self.assertEqual(proof['resume_requests'],1)
   self.assertTrue(proof['rejected']); self.assertFalse(proof['completed'])
   self.assertEqual(proof['rejection_reason'],'socket_write_failed')
   self.assertNotIn('resume_checkpoint',proof)
   with self.assertRaisesRegex(ProtocolError,'^transfer_rejected: socket_write_failed$'):
    verify_transfer(root,plan)

 def test_truncated_archive_file_has_a_distinct_failure_reason(self):
  with self.feed() as (root,port,plan):
   path='/'+ARCHIVE
   self.request(port,path)
   (root/'new'/ARCHIVE).write_bytes(PAYLOAD[:plan.cut])
   self.assertTrue(self.request(port,path,{'Range':f'bytes={plan.cut}-','If-Range':ETAG})[2])
   self.request(port,'/latest.json')  # Serialize after the attempted resume.
   with self.assertRaisesRegex(ProtocolError,'^transfer_rejected: archive_read_failed$'):
    verify_transfer(root,plan)

 def test_tamper_has_distinct_url_without_exercising_cut(self):
  with self.feed() as (root,port,_):
   path='/tampered/'+ARCHIVE; proof=root/TRANSFER_PROOF
   before=proof.read_bytes()
   healthy=json.loads(self.request(port,'/latest.json')[1]); tamper=json.loads(self.request(port,'/tampered/latest.json')[1])
   self.assertEqual(tamper['version'],healthy['version'])
   h=healthy['platforms']['darwin-aarch64']; t=tamper['platforms']['darwin-aarch64']
   self.assertEqual(t['signature'],h['signature']); self.assertNotEqual(t['url'],h['url'])
   self.assertTrue(t['url'].endswith(path))
   self.assertFalse((root/TAMPER_PROOF).exists())
   response,body,truncated=self.request(port,path)
   self.assertEqual((response.status,body,truncated),(200,ALTERED,False))
   self.assertEqual(self.request(port,'/tampered/finalize')[0].status,204)
   self.assertEqual(verify_tamper_transfer(root,TransferPlan(len(PAYLOAD))),
                    {'tamper_full_altered_body_served':True})
   self.assertEqual(proof.read_bytes(),before)

 def test_tamper_partial_or_extra_archive_request_never_proves_completion(self):
  for fault in ('short','oversized','extra','range','head','flush'):
   with self.subTest(fault=fault), self.feed() as (root,port,plan):
    path='/tampered/'+ARCHIVE
    if fault=='short': (root/'feed'/ARCHIVE).write_bytes(ALTERED[:-1])
    if fault=='oversized': (root/'feed'/ARCHIVE).write_bytes(ALTERED+b'x')
    if fault=='extra': self.assertEqual(self.request(port,path)[1],ALTERED)
    if fault=='flush':
     serve=Handler.serve_tampered
     def fail_flush(handler):
      with patch.object(handler.wfile,'flush',side_effect=BrokenPipeError):
       serve(handler)
     with patch.object(Handler,'serve_tampered',fail_flush):
      self.assertEqual(self.request(port,path)[1],ALTERED)
      self.assertEqual(self.request(port,'/latest.json')[0].status,200)
    else:
     self.request(port,path,headers={'Range':'bytes=1-'} if fault=='range' else None,
                  method='HEAD' if fault=='head' else 'GET')
    self.assertEqual(self.request(port,'/tampered/finalize')[0].status,204)
    with self.assertRaisesRegex(ProtocolError,'tamper body not fully served'):
     verify_tamper_transfer(root,plan)


class InstallDiagnostics(unittest.TestCase):
 def fake_process(self, exits_at):
  self.now=0
  case=self
  class Process:
   def poll(self): return 0 if exits_at is not None and case.now>=exits_at else None
   def wait(self, timeout):
    case.assertLessEqual(timeout,1)
    deadline=case.now+timeout
    case.now=min(deadline,exits_at) if exits_at is not None else deadline
    if self.poll() is None: raise subprocess.TimeoutExpired('fixture',timeout)
    return 0
  return Process()

 def test_scheduled_rejection_is_observed_while_original_process_is_live(self):
  proc=self.fake_process(exits_at=None); replies=iter((False,'private error text',True))
  def probe(deadline):
   self.assertIsNone(proc.poll())
   self.assertEqual(deadline,self.now+1)
   return next(replies)
  with patch('smoke_protocol.monotonic',side_effect=lambda:self.now):
   with self.assertRaisesRegex(ProtocolError,'^scheduled_install_rejected$'):
    wait_install_exit(proc,probe)
  self.assertEqual(self.now,2)

 def test_bridge_loss_is_inconclusive_and_exit_does_not_need_another_probe(self):
  for exits_at,late_rejection in ((.5,False),(1.5,False),(.5,True)):
   with self.subTest(exits_at=exits_at,late_rejection=late_rejection):
    proc=self.fake_process(exits_at)
    def probe(deadline):
     self.assertIsNone(proc.poll())
     self.now=deadline
     if late_rejection: return True  # Response arrived only after the original exited.
     raise RuntimeError('bridge gone')
    with patch('smoke_protocol.monotonic',side_effect=lambda:self.now):
     wait_install_exit(proc,probe)
    self.assertEqual(proc.poll(),0)

 def test_unresponsive_bridge_does_not_extend_original_exit_budget(self):
  proc=self.fake_process(exits_at=None)
  def probe(deadline):
   self.assertLess(self.now,deadline)
   self.assertLessEqual(deadline,min(self.now+1,120))
   self.now=deadline
   raise RuntimeError('bridge timed out')
  with patch('smoke_protocol.monotonic',side_effect=lambda:self.now):
   with self.assertRaisesRegex(ProtocolError,'did not restart/exit within 120 seconds'):
    wait_install_exit(proc,probe)
  self.assertEqual(self.now,120)


class AppCleanup(unittest.TestCase):
 @classmethod
 def setUpClass(cls):
  tree=ast.parse((HERE/'driver.py').read_text())
  helpers=[node for node in tree.body if isinstance(node,ast.FunctionDef)
           and node.name in ('stop_child','stop_relaunched')]
  cls.code=compile(ast.Module(body=helpers,type_ignores=[]),'driver.py','exec')

 def helpers(self, **context):
  scope={'pathlib':pathlib,'ProtocolError':ProtocolError}
  scope.update(context)
  exec(self.code,scope)
  return scope

 def test_child_must_be_reaped_even_after_forced_termination(self):
  proc=Mock(); proc.poll.return_value=None
  timeout=subprocess.TimeoutExpired('fixture',10)
  stop=self.helpers(subprocess=subprocess)['stop_child']
  for final in (None,timeout):
   with self.subTest(final=final):
    proc.reset_mock(); proc.wait.side_effect=[timeout,final]
    if final is None: stop(proc)
    else:
     with self.assertRaises(subprocess.TimeoutExpired): stop(proc)
    proc.terminate.assert_called_once()
    proc.kill.assert_called_once()
    self.assertEqual(proc.wait.call_count,2)

 def test_relaunch_cleanup_refuses_unowned_pid_or_live_process(self):
  pid=103
  expected=pathlib.Path('/fixture/Muninn.app/Contents/MacOS/muninn')
  for observed,reason in (('/unrelated','cannot confirm ownership'),(str(expected),'did not exit')):
   with self.subTest(observed=observed):
    signal=Mock()
    ps=Mock(return_value=SimpleNamespace(returncode=0,stdout=observed+'\n'))
    stop=self.helpers(os=SimpleNamespace(kill=signal),subprocess=SimpleNamespace(run=ps),
                      time=SimpleNamespace(monotonic=Mock(side_effect=[0,11])))['stop_relaunched']
    with self.assertRaisesRegex(ProtocolError,reason): stop(pid,expected)
    self.assertEqual([call.args for call in signal.call_args_list],
                     [(pid,0),(pid,0)] if observed=='/unrelated' else [(pid,0),(pid,15),(pid,0)])


class EvidenceProtocol(unittest.TestCase):
 def test_early_download_failure_reports_rejection_only_when_proof_has_one(self):
  with tempfile.TemporaryDirectory() as directory:
   root=pathlib.Path(directory); proof=root/TRANSFER_PROOF
   self.assertIsNone(diagnose_transfer_failure(root))
   proof.write_text('broken JSON')
   self.assertIsNone(diagnose_transfer_failure(root))
   snapshot={'rejected':False,'completed':False}
   proof.write_text(json.dumps(snapshot))
   self.assertEqual(diagnose_transfer_failure(root),snapshot)
   proof.write_text(json.dumps({'rejected':True,'completed':False,'rejection_reason':'wrong_resume_offset'}))
   with self.assertRaisesRegex(ProtocolError,'^transfer_rejected: wrong_resume_offset$'):
    diagnose_transfer_failure(root)

 def test_transfer_rejection_does_not_echo_unrecognized_proof_data(self):
  with tempfile.TemporaryDirectory() as directory:
   root=pathlib.Path(directory); plan=TransferPlan(len(PAYLOAD))
   (root/TRANSFER_PROOF).write_text(json.dumps({
    'rejected':True,'rejection_reason':'https://example.invalid/private-validator',
   }))
   with self.assertRaisesRegex(ProtocolError,'^transfer_rejected: unknown_rejection$'):
    verify_transfer(root,plan)

 def test_audit_sequence_diagnostic_is_fixed_and_identifies_first_mismatch(self):
  with tempfile.TemporaryDirectory() as directory:
   path=pathlib.Path(directory)/AUDIT_CAPTURE; plan=TransferPlan(len(PAYLOAD)); events=audit_events(plan)
   events[-1]['data']['private']='https://example.invalid/private-audit'
   for records,diagnostic in (
    (events[:-1],'audit_stage_missing: slot 13 expected install.install_completed'),
    ([*events,events[-1]],'audit_stage_extra: slot 14 observed install.install_completed'),
    ([*events[:10],events[11],events[10],events[12]],
     'audit_stage_mismatch: slot 11 expected install.install_started, observed install.verification_succeeded'),
   ):
    with self.subTest(diagnostic=diagnostic):
     write_jsonl(path,records)
     with self.assertRaises(ProtocolError) as error: verify_audit(path,plan)
     self.assertEqual(str(error.exception),diagnostic)

 def test_late_flags_report_only_failed_allowlisted_labels(self):
  flags={'replacement_installed':True,'settings_persisted':False,'tabs_persisted':1,
         'https://example.invalid/private-status':False}
  self.assertEqual(failed_flags(flags,('replacement_installed','settings_persisted','tabs_persisted')),
                   ['settings_persisted','tabs_persisted'])

 def test_driver_waits_for_server_post_write_record(self):
  with tempfile.TemporaryDirectory() as directory:
   root=pathlib.Path(directory); plan=TransferPlan(len(PAYLOAD)); path=root/TRANSFER_PROOF
   proof={'size':plan.size,'cut':plan.cut,'initial_requests':1,'resume_requests':1,
          'rejected':False,'rejection_reason':None}
   path.write_text(json.dumps({**proof,'completed':False,'resume_checkpoint':'flushed'}))
   with self.assertRaisesRegex(ProtocolError,'^healthy server did not complete the resumed response$'):
    verify_transfer(root,plan)
   def publish_after_write(_): path.write_text(json.dumps({**proof,'completed':True}))
   with patch('smoke_protocol.sleep',side_effect=publish_after_write) as wait:
    self.assertEqual(verify_transfer(root,plan,settle_seconds=5),{'strict_resume_completed':True})
    wait.assert_called_once()

 def test_missing_native_logs_do_not_fall_back_to_another_home(self):
  with tempfile.TemporaryDirectory() as directory:
   root=pathlib.Path(directory)
   with self.assertRaisesRegex(ValueError,'no Core JSONL'):
    capture_audit(app_logs(root/'home','io.github.iarnvidr.muninn'),root/AUDIT_CAPTURE)

 def test_capture_reads_only_updater_events_from_isolated_native_logs(self):
  with tempfile.TemporaryDirectory() as directory:
   root=pathlib.Path(directory); logs=app_logs(root/'home','io.github.iarnvidr.muninn')
   self.assertEqual(logs,root/'home/Library/Application Support/io.github.iarnvidr.muninn/logs')
   logs.mkdir(parents=True)
   first,second=audit_events(TransferPlan(len(PAYLOAD)))[:2]
   write_jsonl(logs/'muninn.previous.jsonl',[{'event':'unrelated'},first])
   write_jsonl(logs/'muninn.jsonl',[second])
   with (logs/'muninn.jsonl').open('a') as log: log.write('{"event":')
   capture_audit(logs,root/AUDIT_CAPTURE)
   self.assertEqual([json.loads(line) for line in (root/AUDIT_CAPTURE).read_text().splitlines()],[first,second])

 def test_tampered_mode_usable_marker_does_not_require_healthy_fixture_theme(self):
  driver=(HERE/'driver.py').read_text()
  self.assertIn("usable=valid_settings(settings) and proc.poll() is None",driver)
  self.assertNotIn("usable=valid_settings(settings) and settings.get('theme')=='classified_light'",driver)
  self.assertIn("failed=[name for name,passed in",driver)
  self.assertIn("if failed: raise RuntimeError('tamper rejection assertions failed: '+', '.join(failed))",driver)
  self.assertLess(driver.index("(root/'tampered-result.json').write_text"),driver.index("if failed: raise RuntimeError"))
 def test_settings_response_requires_valid_object_and_theme(self):
  tree=ast.parse((HERE/'driver.py').read_text())
  fn=next(n for n in tree.body if isinstance(n,ast.FunctionDef) and n.name=='valid_settings')
  helper=ast.Module(body=[fn],type_ignores=[])
  namespace={}; exec(compile(helper,'driver.py','exec'),namespace)
  valid=namespace['valid_settings']
  self.assertTrue(valid({'theme':'classified_light'}))
  for malformed in (None,{},[],{'theme':None},{'theme':3},{'error':'unavailable'}):
   self.assertFalse(valid(malformed))
 def test_driver_state_identity_keys_match_native_schema(self):
  driver=(HERE/'driver.py').read_text()
  schema_path=HERE.parent.parent/'src-tauri/src/e2e.rs'
  if schema_path.exists(): schema=schema_path.read_text()
  else:  # Sparse updater-smoke checkout.
   schema=subprocess.check_output(['git','show','HEAD:src-tauri/src/e2e.rs'],cwd=HERE,text=True)
  self.assertIn('state["process_id"]',schema)
  self.assertIn("before.get('process_id')",driver)
  self.assertIn("after_state.get('process_id')",driver)
  self.assertIn("before.get('executable_path')",driver)
  self.assertIn("after_state.get('executable_path')",driver)
  self.assertIn("'op':'state'",driver)
  self.assertIn('before=native_state()',driver)
  self.assertIn('after_state=native_state()',driver)
  self.assertNotIn("invoke('state'",driver)
  self.assertIn('def schedule_install()',driver)
  self.assertIn('setTimeout(() => { Muninn.invoke',driver)
  self.assertIn('os.replace(tmp,command)',driver)
  self.assertIn('owned_pid=after_pid',driver)
  self.assertIn('stop_relaunched(owned_pid, pathlib.Path(expected_executable))',driver)
  self.assertLess(driver.index('wait_install_exit(proc,probe_install_rejection)'),
                  driver.index('after=wait_bridge(); after_state=native_state()'))
  self.assertNotIn("root/'healthy'/'Muninn.app'",driver)
  self.assertNotIn('has_process_id',driver)
 def test_marker_uses_persistable_youtube_search_and_restart_checked_before_reads(self):
  tree=ast.parse((HERE/'driver.py').read_text())
  source=(HERE/'driver.py').read_text()
  self.assertIn("https://www.youtube.com/results?search_query=",source)
  healthy=source.index("after_pid=after_state.get('process_id')")
  guarded=source.index("after_pid==before_pid",healthy)
  settings=source.index("post_settings=api('GET','/api/settings')",healthy)
  self.assertLess(guarded,settings)
  self.assertLess(source.index("if not after_exe",healthy),settings)
 def test_install_schedule_and_probe_share_a_boolean_only_rejection_marker(self):
  if not shutil.which('node'): self.skipTest('node is unavailable')
  tree=ast.parse((HERE/'driver.py').read_text())
  def expression(name):
   fn=next(n for n in tree.body if isinstance(n,ast.FunctionDef) and n.name==name)
   call=next(n for n in ast.walk(fn) if isinstance(n,ast.Call) and isinstance(n.func,ast.Name) and n.func.id=='bridge')
   return ast.literal_eval(call.args[0])
  js='\n'.join([
   'const assert = require("node:assert/strict");',
   'const window = {}; let pending;',
   'function setTimeout(fn, delay) { assert.equal(delay, 150); assert.equal(pending, undefined); pending = fn; }',
   'const Muninn = {invoke(cmd) { assert.equal(cmd, "updater_install"); return Promise.reject("private error"); }};',
   'async function schedule() { return await ('+expression('schedule_install')+'); }',
   'async function probe() { return await ('+expression('probe_install_rejection')+'); }',
   '(async () => {',
   '  assert.deepEqual(await schedule(), {scheduled: true});',
   '  assert.equal(await probe(), false);',
   '  pending();',
   '  await Promise.resolve(); // Let the rejection handler set the marker.',
   '  assert.equal(await probe(), true);',
   '  assert.deepEqual(Object.values(window), [true]);',
   '})().catch(err => { console.error(err); process.exitCode = 1; });',
  ])
  result=subprocess.run(['node','-e',js],capture_output=True)
  self.assertEqual(result.returncode,0,result.stderr.decode())
 def test_missing_evidence_fails_closed(self):
  with tempfile.TemporaryDirectory() as d:
   result=run(d); self.assertNotEqual(result.returncode,0); self.assertIn(b'FAIL',result.stderr)
   self.assertFalse((pathlib.Path(d)/'public').exists())
 def test_failed_evidence_has_only_safe_labels_and_no_public_receipt(self):
  with tempfile.TemporaryDirectory() as d:
   root=pathlib.Path(d); make_feed(root); plan=TransferPlan(len(PAYLOAD))
   write_jsonl(root/AUDIT_CAPTURE,audit_events(plan))
   h={**BASE_H,'replacement_installed':False,'tabs_persisted':False}
   (root/'healthy-result.json').write_text(json.dumps(h))
   (root/'tampered-result.json').write_text(json.dumps(BASE_T))
   proof={'size':plan.size,'cut':plan.cut,'initial_requests':1,'resume_requests':1,'completed':True,'rejected':False}
   for transport,diagnostic in (
    (proof,b'missing or false evidence: replacement_installed, tabs_persisted'),
    ({**proof,'rejected':True,'rejection_reason':'wrong_resume_validator'},b'transfer_rejected: wrong_resume_validator'),
    ({**proof,'rejected':True,'rejection_reason':'https://example.invalid/private'},b'transfer_rejected: unknown_rejection'),
   ):
    with self.subTest(diagnostic=diagnostic):
     (root/TRANSFER_PROOF).write_text(json.dumps(transport))
     result=run(root)
     self.assertNotEqual(result.returncode,0)
     self.assertEqual(result.stderr,b'FAIL: invalid updater smoke evidence: '+diagnostic+b'\n')
     self.assertFalse((root/'public').exists())
   (root/TRANSFER_PROOF).write_text(json.dumps(proof))
   (root/AUDIT_CAPTURE).write_bytes(b'{\xff private audit data}\n')
   result=run(root)
   self.assertNotEqual(result.returncode,0)
   self.assertEqual(result.stderr,b'FAIL: invalid updater smoke evidence: audit_invalid_json\n')
   self.assertFalse((root/'public').exists())

 def test_complete_evidence_and_negative_identity_and_reason(self):
  with tempfile.TemporaryDirectory() as d:
   root=pathlib.Path(d); h=copy.deepcopy(BASE_H); t=copy.deepcopy(BASE_T)
   make_feed(root); make_tamper_evidence(root)
   plan=TransferPlan(len(PAYLOAD)); events=audit_events(plan); write_jsonl(root/AUDIT_CAPTURE,events)
   proof={'size':plan.size,'cut':plan.cut,'initial_requests':1,'resume_requests':1,'completed':True,'rejected':False}
   (root/TRANSFER_PROOF).write_text(json.dumps(proof))
   def write():
    (root/'healthy-result.json').write_text(json.dumps(h)); (root/'tampered-result.json').write_text(json.dumps(t))
   h['private_diagnostic']='https://example.invalid/private'; t['not_allowlisted']=True
   def verify():
    # Each invocation uses a fresh receipt, just like the native wrapper.
    shutil.rmtree(root/'public',ignore_errors=True)
    return run(root)
   write(); result=verify(); self.assertEqual(result.returncode,0,result.stderr)
   emitted=json.loads((root/'public/evidence.json').read_text())
   self.assertEqual(emitted,{'healthy':{k:v for k,v in BASE_H.items() if k!='restart_identity'},
                             'tampered':{**{k:v for k,v in BASE_T.items() if k!='tamper_status'},**TAMPER_FLAGS}})
   for mode, flags in emitted.items():
    self.assertEqual(json.loads((root/f'public/{mode}-result.json').read_text()),flags)
    self.assertTrue(all(value is True for value in flags.values()))
   for key,value in [('after_pid',101),('after_pid',True),('actual_executable','/wrong/app')]:
    bad=copy.deepcopy(h); bad['restart_identity'][key]=value
    (root/'healthy-result.json').write_text(json.dumps(bad)); self.assertIn(b'restart identity',verify().stderr)
   for bad_status in (
    {'state':'failed','reason':'signature failed'},
    {'state':'failed','reason':'different_reason'},
    {'state':'available','reason':'signature_verification_failed'},
    {'state':'failed','status':{'reason':'signature_verification_failed'}},
   ):
    bad=copy.deepcopy(t); bad['tamper_status']=bad_status
    (root/'healthy-result.json').write_text(json.dumps(h)); (root/'tampered-result.json').write_text(json.dumps(bad))
    self.assertIn(b'wrong tamper failure reason',verify().stderr)
   write()
   for key,value in [('completed',False),('rejected',True),('resume_requests',2),('initial_requests',True),('cut',plan.cut+1)]:
    (root/TRANSFER_PROOF).write_text(json.dumps({**proof,key:value}))
    self.assertIn(b'FAIL: invalid updater smoke evidence:',verify().stderr)
   (root/TRANSFER_PROOF).write_text(json.dumps(proof))
   for missing in (4,6,8,9,10,11,12):
    write_jsonl(root/AUDIT_CAPTURE,events[:missing]+events[missing+1:])
    self.assertIn(b'audit_stage_',verify().stderr)
   for index,key,value in [(4,'retain_partial',False),(4,'reason','no_bytes_timeout'),
                           (6,'mode','restarted'),(6,'downloaded',0),
                           (12,'restart_requested',False),(11,'generation',2)]:
    bad=copy.deepcopy(events); bad[index]['data'][key]=value
    write_jsonl(root/AUDIT_CAPTURE,bad)
    self.assertIn(b'FAIL: invalid updater smoke evidence:',verify().stderr)
   write_jsonl(root/AUDIT_CAPTURE,[*events[:10],events[11],events[10],events[12]])
   self.assertIn(b'audit_stage_mismatch',verify().stderr)
   write_jsonl(root/AUDIT_CAPTURE,events)
   for key in ('resume_206_observed','retry_observed','ready_to_install_observed','install_completed'):
    (root/'healthy-result.json').write_text(json.dumps({**h,key:1}))
    self.assertIn(b'missing or false evidence: '+key.encode(),verify().stderr)

 def test_tamper_evidence_rejects_bad_body_proof_or_native_sequence(self):
  with tempfile.TemporaryDirectory() as d:
   root=pathlib.Path(d); make_feed(root); logs=make_tamper_evidence(root)
   plan=TransferPlan(len(PAYLOAD)); write_jsonl(root/AUDIT_CAPTURE,audit_events(plan))
   (root/'healthy-result.json').write_text(json.dumps(BASE_H))
   (root/'tampered-result.json').write_text(json.dumps({**BASE_T,**TAMPER_FLAGS}))
   (root/TRANSFER_PROOF).write_text(json.dumps({'size':plan.size,'cut':plan.cut,
        'initial_requests':1,'resume_requests':1,'completed':True,'rejected':False}))
   def reject():
    result=run(root)
    self.assertNotEqual(result.returncode,0)
    self.assertIn(b'FAIL:',result.stderr)
    self.assertNotIn(b'PRIVATE',result.stderr)
    self.assertFalse((root/'public').exists())
   path=root/TAMPER_PROOF; proof=json.loads(path.read_text())
   path.unlink(); reject()
   for bad in ({'completed':False},{'requests':True},{'requests':2},{'bytes_sent':len(ALTERED)-1},
               {'sha256':hashlib.sha256(PAYLOAD).hexdigest()},{'sha256':'PRIVATE'}):
    with self.subTest(proof=bad):
     path.write_text(json.dumps({**proof,**bad})); reject()
   path.write_text(json.dumps(proof))
   (root/'feed'/ARCHIVE).write_bytes(PAYLOAD); reject()
   (root/'feed'/ARCHIVE).write_bytes(ALTERED)
   events=tamper_audit_events(); completed,verification,terminal=events[-3:]
   wrong_gen={**verification,'data':{**verification['data'],'generation':3}}
   short={**completed,'data':{**completed['data'],'downloaded':plan.size-1}}
   wrong_reason={**terminal,'data':{**terminal['data'],'reason':'PRIVATE'}}
   ready={**terminal,'event':'updater.ready_to_install'}
   install={'event':'updater.install_started','data':{'generation':3,'operation':'install'}}
   for tail in ([completed,terminal],[verification,completed,terminal],[completed,verification],
                [completed,wrong_gen,terminal],[short,verification,terminal],
                [completed,verification,wrong_reason],[completed,verification,terminal,ready],
                [completed,verification,terminal,install],[completed,verification,terminal,terminal]):
    with self.subTest(tail=tail):
     write_jsonl(logs/'muninn.previous.jsonl',events[:-3])
     write_jsonl(logs/'muninn.jsonl',tail)
     reject()
   write_jsonl(logs/'muninn.previous.jsonl',events[:-1])
   write_jsonl(logs/'muninn.jsonl',[terminal])
   with (logs/'muninn.jsonl').open('a') as log: log.write('{"event":"updater.ready_to_install"')
   reject()
   healthy_logs=app_logs(root/'home',BUNDLE_ID); healthy_logs.mkdir(parents=True)
   write_jsonl(healthy_logs/'muninn.jsonl',events)
   shutil.rmtree(root/'tamper-home'); reject()
   (root/'tamper-home').symlink_to(root/'home',target_is_directory=True); reject()

class ClientResumeDiagnostics(unittest.TestCase):
 def setUp(self):
  directory=tempfile.TemporaryDirectory(); self.addCleanup(directory.cleanup)
  self.home=pathlib.Path(directory.name)/'home'
  self.logs=app_logs(self.home,BUNDLE_ID)
  self.logs.mkdir(parents=True)
  self.previous=self.logs/'muninn.previous.jsonl'
  self.current=self.logs/'muninn.jsonl'
  self.plan=TransferPlan(100)
  events=audit_events(self.plan)
  self.prefix=events[:7]
  self.start,self.second,self.resume=events[0],events[5],events[6]
  self.complete,self.verified,self.ready=events[7:10]
  self.progress=self.sample(self.plan.cut+1)

 def sample(self,downloaded):
  return {'event':'updater.download_progress','data':{
   'operation':'download','generation':2,'downloaded':downloaded,'content_length':self.plan.size}}

 def observe(self):
  return diagnose_client_resume(self.home,BUNDLE_ID,self.plan)

 def test_strongest_positive_observation_across_rotation(self):
  write_jsonl(self.previous,[{'event':'core.started'},
    {'event':'updater.check_finished','data':{'operation':'check','generation':1}},
    self.start,{'event':'updater.manifest_check_completed','data':{
      'operation':'download','generation':2,'update_available':True}},
    *self.prefix[1:3],self.sample(self.plan.cut),*self.prefix[3:5]])
  failed_attempt={'event':'updater.download_attempt_failed','data':{
   **self.progress['data'],'attempt':2,'reason':'no_bytes_timeout'}}
  terminal={'event':'updater.download_failed','data':{
   **self.start['data'],'reason':'no_bytes_timeout'}}
  for suffix,expected in (
      ([], 'resumed'),([self.sample(self.plan.cut)], 'resumed'),([failed_attempt], 'resumed'),
      ([self.progress], 'progress_early'),([self.progress,self.verified], 'progress_early'),
      ([self.progress,failed_attempt,terminal], 'progress_early'),
      ([self.complete], 'complete'),([self.ready], 'complete'),
      ([self.progress,self.complete,self.verified,self.ready], 'complete')):
   with self.subTest(suffix=suffix):
    write_jsonl(self.current,[*self.prefix[5:],*suffix])
    self.assertEqual(self.observe(),expected)

 def test_latest_client_sample_splits_at_resumed_body_midpoint(self):
  cut,size=self.plan.cut,self.plan.size
  midpoint=cut+(size-cut+1)//2
  for value,expected in ((cut,'resumed'),(midpoint-1,'progress_early'),
                         (midpoint,'progress_late'),(size,'progress_late')):
   with self.subTest(value=value):
    write_jsonl(self.current,[self.start,self.resume,self.sample(cut),self.sample(value)])
    self.assertEqual(self.observe(),expected)

 def test_attempt2_backoff_requires_matching_retry(self):
  cut,size=self.plan.cut,self.plan.size
  for samples,value,reason,retain,expected in (
      ([],cut,'no_bytes_timeout',True,'resumed'),
      ([],cut+5,'network_error',True,'resumed'),  # The failed byte count is not a sample.
      ([self.progress],cut+5,'incomplete_body',True,'progress_early'),
      ([self.progress],cut+5,'invalid_content_range',False,'progress_early'),
      ([self.progress],size,'network_error',False,'progress_early'),
  ):
   with self.subTest(reason=reason,value=value):
    failed,retry=attempt2_retry(self.plan,value,reason,retain)
    write_jsonl(self.previous,[self.start,self.resume,*samples,failed])
    write_jsonl(self.current,[])
    self.assertEqual(self.observe(),expected)
    write_jsonl(self.current,[retry])
    self.assertEqual(self.observe(),'backoff')

 def test_attempt2_backoff_requires_a_matching_retry_and_no_later_transfer(self):
  failed,retry=attempt2_retry(self.plan,self.plan.cut+1)
  before_retry=[self.start,self.resume,self.progress,failed]
  third,third_response=({**entry,'data':{**entry['data'],'attempt':3,'downloaded':self.plan.cut+1}}
                        for entry in (self.second,self.resume))
  for records in (
      [*before_retry[:-1],retry], [*before_retry,retry,retry],
      *([*before_retry,retry,event] for event in (third,third_response,self.progress,self.complete,self.ready)),
      [*before_retry[:-1],{**failed,'data':{k:v for k,v in failed['data'].items() if k!='http_status'}},retry],
      *([*before_retry[:-1],{**failed,'data':{**failed['data'],key:value}},retry]
        for key,value in (('http_status',503),('attempt',1),('downloaded',self.plan.cut))),
      [*before_retry[:-1],*attempt2_retry(self.plan,self.plan.cut+1,reason='http_status')],
      [*before_retry[:-1],*attempt2_retry(self.plan,self.plan.size,reason='incomplete_body',retain_partial=False)],
  ):
   with self.subTest(records=records):
    write_jsonl(self.current,records)
    self.assertIsNone(self.observe())
  for key,value in (
      ('generation',3),('operation','install'),('attempt',3),('attempt',2.0),
      ('downloaded',0),('downloaded',self.plan.cut+2),('content_length',None),
      ('reason','network_error'),('reason',[]),('max_attempts',3),('delay_ms',2000),
      ('delay_ms',4000.0),('retain_partial',1),('retain_partial',False),
  ):
   with self.subTest(key=key,value=value):
    write_jsonl(self.current,[*before_retry,{**retry,'data':{**retry['data'],key:value}}])
    self.assertIsNone(self.observe())
  for key in ('downloaded','content_length','max_attempts','delay_ms','retain_partial'):
   with self.subTest(missing=key):
    write_jsonl(self.current,[*before_retry,{**retry,'data':{k:v for k,v in retry['data'].items() if k!=key}}])
    self.assertIsNone(self.observe())

 def test_only_started_and_exact_resumed_response_are_required(self):
  for prelude in ([], self.prefix[1:3], self.prefix[3:5], [self.second],
                  [self.sample(self.plan.cut)], self.prefix[1:6]):
   with self.subTest(prelude=prelude):
    write_jsonl(self.current,[self.start,*prelude,self.resume])
    self.assertEqual(self.observe(),'resumed')
    write_jsonl(self.current,[self.start,*prelude,self.resume,self.progress])
    self.assertEqual(self.observe(),'progress_early')
    write_jsonl(self.current,[self.start,*prelude,self.resume,self.complete])
    self.assertEqual(self.observe(),'complete')

 def test_missing_inconsistent_or_ambiguous_generation_falls_back(self):
  for records in (
      self.prefix[:-1],self.prefix[1:],
      [*self.prefix,self.start],  # Duplicate anchor, even with the same generation.
      [*self.prefix,{**self.start,'data':{'operation':'download','generation':3}}],
      [*self.prefix,self.second],  # An additional attempt cannot be attributed to the fixture.
      [self.start,self.resume,self.resume],
      [self.start,self.second,self.prefix[2],self.resume],
      [self.start,self.complete,self.resume],
      [self.start,self.resume,{**self.second,'data':{**self.second['data'],'attempt':3}},self.progress],
      [self.start,self.resume,{**self.progress,'event':'updater.download_failed',
                             'data':{**self.progress['data'],'reason':'offline'}},self.progress],
      [*self.prefix,{'event':'updater.check_started','data':{'operation':'check','generation':3}}],
      [*self.prefix[:-1],self.progress,self.resume],
      [*self.prefix[:3],self.progress,*self.prefix[3:]],
      [*self.prefix,self.progress,self.sample(self.plan.cut)],
      [*self.prefix,self.sample(self.plan.size+1)],
      [*self.prefix,self.sample(True)],
      [*self.prefix,self.ready,self.complete],
      [*self.prefix,{**self.ready,'event':'updater.cancelled'}],
  ):
   with self.subTest(records=records):
    write_jsonl(self.current,records)
    self.assertIsNone(self.observe())
  for index,record,key,value in (
      (6,self.resume,'generation',3),(0,self.start,'generation',True),
      (5,self.second,'range_requested',1),(5,self.second,'downloaded',self.plan.cut-1),
      (4,self.prefix[4],'retain_partial',False),(3,self.prefix[3],'reason',[]),
      (6,self.resume,'attempt',2.0),
      (6,self.resume,'downloaded',self.plan.cut-1),(6,self.resume,'mode','restarted'),
      (6,self.resume,'attempt',1),(6,self.resume,'content_length',self.plan.size+1),
      (7,self.progress,'operation','install'),(7,self.progress,'generation',3),
      (7,self.progress,'content_length',self.plan.size+1),
      (7,self.complete,'downloaded',self.plan.size-1),(7,self.ready,'generation',3),
  ):
   with self.subTest(record=record,key=key,value=value):
    corrupt={**record,'data':{**record['data'],key:value}}
    write_jsonl(self.current,[*self.prefix[:index],corrupt,*self.prefix[index+1:]])
    self.assertIsNone(self.observe())

 def test_missing_malformed_and_partial_jsonl(self):
  self.assertIsNone(self.observe())
  for suffix,expected in (
      (json.dumps(self.progress).encode(),'resumed'),  # Valid JSON, but not a full line.
      (b'{"event":','resumed'),
      (b'{"event":\n',None),(b'{\xff}\n',None),(b'[]\n',None),
      (b'{"event":"updater.download_progress","data":[]}\n',None),
      (b'{"event":"updater.download_started","event":"other"}\n',None),
      (b'{"event":"other","data":NaN}\n',None),
  ):
   with self.subTest(suffix=suffix):
    write_jsonl(self.current,self.prefix)
    self.current.write_bytes(self.current.read_bytes()+suffix)
    self.assertEqual(self.observe(),expected)
  self.previous.write_bytes(b'{"event":')  # Never splice or skip a torn rotated line.
  self.assertIsNone(self.observe())

 def test_bounded_scan_does_not_skip_over_limit_or_follow_links(self):
  write_jsonl(self.current,self.prefix)
  self.previous.write_bytes(b'{"event":"other","data":"'+b'x'*65536+b'"}\n')
  self.assertIsNone(self.observe())
  with self.previous.open('wb') as log: log.truncate(3*1024*1024)
  self.assertIsNone(self.observe())
  self.previous.unlink()
  elsewhere=self.logs/'not-a-log'; write_jsonl(elsewhere,self.prefix)
  self.current.unlink(); self.current.symlink_to(elsewhere)
  self.assertIsNone(self.observe())

 def test_rotation_during_snapshot_falls_back(self):
  write_jsonl(self.previous,self.prefix[:5]); write_jsonl(self.current,self.prefix[5:])
  stat_log=os.stat
  def rotate_then_stat(path,**kwargs):
   if path==self.previous.name:
    self.current.replace(self.previous)
    write_jsonl(self.current,[self.progress])
   return stat_log(path,**kwargs)
  with patch('smoke_protocol.os.stat',side_effect=rotate_then_stat):
   self.assertIsNone(self.observe())


class ReadyDownloadDiagnostics(unittest.TestCase):
 def setUp(self):
  # Exercise the driver helpers without running the native driver entrypoint.
  tree=ast.parse((HERE/'driver.py').read_text())
  names={'_Milestone','_ClientDeadlineProgress','_DownloadPollProgress','bridge','wait_state','_note_download_failure',
         '_deadline_snapshot_milestone','_wait_download_ready','_ResumeFloor','_classify_resume_floor',
         '_record_failure','_classify_resume_midpoint'}
  declarations=[node for node in tree.body if isinstance(node,(ast.ClassDef,ast.FunctionDef))
                and node.name in names]
  self.clock=Mock(monotonic=Mock(return_value=0),time_ns=Mock(return_value=1))
  self.driver=dict(Enum=Enum,time=self.clock,json=json,pathlib=pathlib,math=math,
                   RESUME_HEADERS_MONOTONIC=RESUME_HEADERS_MONOTONIC, RESUME_MIDPOINT=RESUME_MIDPOINT,
                   MAX_RATE=MAX_RATE,paced_chunk_size=paced_chunk_size,
                   shared_monotonic_clock=Mock(return_value=True),
                   ProtocolError=ProtocolError,diagnose_transfer_failure=diagnose_transfer_failure,
                   diagnose_client_resume=Mock(side_effect=diagnose_client_resume))
  exec(compile(ast.Module(body=declarations,type_ignores=[]),'driver.py','exec'),self.driver)
  self.enum=self.driver['_Milestone']

 def test_status_and_timing_use_only_existing_observations(self):
  for status,elapsed,label,sleeps in (
      ('failed',1,'ready_download_updater_failed',[]),
      ('ready_to_install',120,'ready_download_early',[]),
      ('ready_to_install',190,'ready_download_late',[]),
      ('downloading',190,'ready_download_deadline_server_complete',[(0,)]),
      (None,1,'ready_download_bridge',[]),
      ('ready_to_install',130,'ready_download',[]),
  ):
   with self.subTest(status=status,elapsed=elapsed), tempfile.TemporaryDirectory() as d:
    self.clock.reset_mock()
    self.clock.monotonic.return_value=0
    self.driver['milestone']=self.enum.READY_DOWNLOAD
    reply={'state':status,'reason':'private updater data'} if status else None
    calls=[]
    def invoke(name,*,deadline,note_failure):
     calls.append((name,deadline))
     if name=='updater_status':
      self.clock.monotonic.return_value=elapsed
      return reply
    self.driver['invoke']=invoke
    proc=Mock(poll=Mock(return_value=None)); root=pathlib.Path(d)
    proof={'size':100,'cut':50,'initial_requests':1,'resume_requests':1,'rejected':False,
           'completed':status=='downloading','rejection_reason':None,'resume_checkpoint':'flushed'}
    with patch('smoke_protocol.read_transfer',return_value=proof) as read:
     wait=self.driver['_wait_download_ready']
     if label=='ready_download':
      self.assertEqual(wait(proc,root,TransferPlan(100),root/'home',BUNDLE_ID),(reply,elapsed))
      read.assert_not_called()
     else:
      with self.assertRaises(RuntimeError): wait(proc,root,TransferPlan(100),root/'home',BUNDLE_ID)
      read.assert_called_once_with(root)
    self.assertEqual(self.driver['milestone'].value,label)
    self.assertEqual(calls,[('updater_download',190),('updater_status',190)])
    proc.poll.assert_called_once_with()
    self.driver['diagnose_client_resume'].assert_not_called()
    self.assertEqual([call.args for call in self.clock.sleep.call_args_list],sleeps)

 def test_one_shot_rejection_precedence_and_original_exception_identity(self):
  root=pathlib.Path('unused')
  for observation,proof,reason in (
      (None,{'size':100,'cut':50,'initial_requests':1,'resume_requests':1,
             'completed':True,'rejected':False},None),
      (self.enum.READY_DOWNLOAD_DEADLINE_NO_READY,
       {'rejected':True,'rejection_reason':'wrong_resume_offset','resume_checkpoint':'headers'},'wrong_resume_offset'),
      (self.enum.READY_DOWNLOAD_BRIDGE,
       {'rejected':True,'rejection_reason':'private input'},'unknown_rejection'),
  ):
   with self.subTest(observation=observation):
    self.driver['milestone']=self.enum.READY_DOWNLOAD
    original=RuntimeError('updater status timeout')  # Message alone proves nothing.
    def invoke(name,*,deadline,note_failure):
     if observation is not None: note_failure(observation)
     raise original
    self.driver['invoke']=Mock(side_effect=invoke)
    with patch('smoke_protocol.read_transfer',return_value=proof) as read:
     with self.assertRaises((RuntimeError,ProtocolError)) as caught:
      self.driver['_wait_download_ready'](None,root,TransferPlan(100),root/'home',BUNDLE_ID)
     read.assert_called_once_with(root)
    self.driver['invoke'].assert_called_once()  # No status poll after command failure.
    self.driver['diagnose_client_resume'].assert_not_called()
    if reason is not None:
     self.assertIsInstance(caught.exception,ProtocolError)
     self.assertEqual(str(caught.exception),'transfer_rejected: '+reason)
     self.assertIs(self.driver['milestone'],self.enum.READY_DOWNLOAD_TRANSFER_REJECTED)
    else:
     self.assertIs(caught.exception,original)
     self.assertIs(self.driver['milestone'],self.enum.READY_DOWNLOAD)

 def test_deadline_refines_only_from_valid_snapshot_and_reraises_original(self):
  base={'size':2,'cut':1,'initial_requests':1,'resume_requests':1,'completed':True,'rejected':False}
  fallback='ready_download_deadline_no_ready'
  incomplete={**base,'completed':False,'rejection_reason':None}
  # The JSON decoder can use a separate C recursion limit.
  deeply_nested=b'['*100_000+b'0'+b']'*100_000
  with self.assertRaises(RecursionError):
   json.loads(deeply_nested.decode())
  for data,label in (
      ({**base,'initial_requests':0,'resume_requests':0,'completed':False},'ready_download_deadline_no_initial'),
      ({**base,'resume_requests':0,'completed':False},'ready_download_deadline_initial_only'),
      ({**base,'completed':False,'resume_checkpoint':'headers'},'ready_download_deadline_resume_incomplete'),
      (incomplete,'ready_download_deadline_resume_incomplete'),
      *(({**incomplete,'resume_checkpoint':stage},'ready_download_deadline_resume_'+stage)
        for stage in ('accepted','headers','flushed')),
      *(({**incomplete,'resume_checkpoint':bad},'ready_download_deadline_resume_incomplete')
        for bad in ('private','Headers',None,[],{'stage':'flushed'},True)),
      ({**incomplete,'resume_requests':0,'resume_checkpoint':'flushed'},'ready_download_deadline_initial_only'),
      ({**incomplete,'completed':True,'resume_checkpoint':'flushed'},'ready_download_deadline_server_complete'),
      (base,'ready_download_deadline_server_complete'),
      (None,fallback),  # No file, unlike a published zero-request snapshot.
      (b'{broken JSON',fallback),
      (deeply_nested,fallback),
      ([],fallback),
      ({k:v for k,v in base.items() if k!='completed'},fallback),
      ({**base,'size':3},fallback),
      ({**base,'size':2.0},fallback),
      ({**base,'cut':2},fallback),
      ({**base,'cut':True},fallback),
      ({**base,'initial_requests':True},fallback),
      ({**base,'resume_requests':True},fallback),
      ({**base,'completed':1},fallback),
      ({**base,'rejected':0},fallback),
      ({**base,'rejected':1,'rejection_reason':'extra_request'},fallback),
      ({**base,'rejection_reason':'extra_request'},fallback),
      ({**base,'initial_requests':0},fallback),
      ({**base,'resume_requests':0},fallback),
      ({**base,'resume_requests':2},fallback),
  ):
   case='deeply nested JSON' if data is deeply_nested else data
   with self.subTest(data=case), tempfile.TemporaryDirectory() as d:
    root=pathlib.Path(d)
    if data is not None:
     (root/TRANSFER_PROOF).write_bytes(data if isinstance(data,bytes) else json.dumps(data).encode())
    self.driver['milestone']=self.enum.READY_DOWNLOAD
    original=RuntimeError('native E2E bridge timed out')
    def invoke(name,*,deadline,note_failure):
     note_failure(self.enum.READY_DOWNLOAD_DEADLINE_NO_READY)
     raise original
    self.driver['invoke']=Mock(side_effect=invoke)
    with patch('smoke_protocol.read_transfer',wraps=read_transfer) as read:
     with self.assertRaises(RuntimeError) as caught:
      self.driver['_wait_download_ready'](None,root,TransferPlan(2),root/'home',BUNDLE_ID)
     read.assert_called_once_with(root)
    self.driver['invoke'].assert_called_once()
    self.assertIs(caught.exception,original)
    self.assertEqual(self.driver['milestone'].value,label)

 def test_only_header_deadline_reads_client_logs_and_preserves_original_error(self):
  plan=TransferPlan(100)
  audit=audit_events(plan)
  prefix=[audit[0],audit[6]]  # Started and exact resumed response; no attempt prelude.
  proof={'size':plan.size,'cut':plan.cut,'initial_requests':1,'resume_requests':1,
         'completed':False,'rejected':False,'rejection_reason':None,'resume_checkpoint':'headers'}
  for server,events,label,reads_app,linked_parent in (
      (proof, [], 'resume_headers', True, False),
      (proof, prefix, 'resume_headers', True, True),
      (proof, prefix, 'client_resumed', True, False),
      (proof, [*prefix,*attempt2_retry(plan,plan.cut+1)], 'client_backoff', True, False),
      (proof, [*prefix,{'event':'updater.download_progress','data':{
        'operation':'download','generation':2,'downloaded':plan.cut+1,'content_length':plan.size}},
        *attempt2_retry(plan,plan.cut+1)], 'client_backoff', True, False),
      (proof, [*prefix,audit[7]], 'client_complete', True, False),
      ({**proof,'completed':True}, prefix, 'server_complete', False, False),
      ({**proof,'resume_checkpoint':'flushed'}, prefix, 'resume_flushed', False, False),
  ):
   with self.subTest(label=label,linked_parent=linked_parent), tempfile.TemporaryDirectory() as d:
    root=pathlib.Path(d); home=root/'home'; logs=app_logs(home,BUNDLE_ID)
    logs.mkdir(parents=True)
    write_jsonl(logs/'muninn.jsonl',events)
    if linked_parent:
     # The final logs directory and files are real and valid, but outside HOME.
     library=home/'Library'; outside=library.rename(root/'outside')
     library.symlink_to(outside,target_is_directory=True)
    original=RuntimeError('updater status timeout')
    def invoke(name,*,deadline,note_failure):
     note_failure(self.enum.READY_DOWNLOAD_DEADLINE_NO_READY)
     raise original
    self.driver['invoke']=Mock(side_effect=invoke)
    inspect=self.driver['diagnose_client_resume']; inspect.reset_mock()
    with patch('smoke_protocol.read_transfer',return_value=server) as read:
     with self.assertRaises(RuntimeError) as caught:
      self.driver['_wait_download_ready'](None,root,plan,home,BUNDLE_ID)
     read.assert_called_once_with(root)
    self.assertIs(caught.exception,original)
    self.assertEqual(self.driver['milestone'].value,'ready_download_deadline_'+label)
    self.driver['invoke'].assert_called_once()
    if reads_app: inspect.assert_called_once_with(home,BUNDLE_ID,plan)
    else: inspect.assert_not_called()
    self.assertEqual(list(logs.iterdir()),[logs/'muninn.jsonl'])
    self.assertFalse((root/AUDIT_CAPTURE).exists())

 def test_resume_floor_observes_deadline_not_proof_read_time(self):
  classify=self.driver['_classify_resume_floor']
  plan=TransferPlan(100)  # 65s resumed duration, 190s total deadline.
  for headers,read_at,expected in (
      (1124,1192,'resume_floor_before_deadline'),(1126,1192,'resume_floor_after_deadline'),
      (1125,1192,None),(True,1192,None),(float('nan'),1192,None),
      (999,1192,None),(1193,1192,None),(1124,None,None),(1124,1189,None),
  ):
   with self.subTest(headers=headers,read_at=read_at):
    label=classify(headers,1000,1190,read_at,plan)
    self.assertEqual(label.value if label else None,expected)

 def test_midpoint_floor_uses_the_cap_and_a_real_first_crossing(self):
  classify=self.driver['_classify_resume_midpoint']; plan=TransferPlan(604181)
  for sample,expected in (([1189.75,460105],'resume_midpoint_cap_after_deadline'),
                          ([1189.50,460105],None),([1189.25,460105],None),
                          ([1189.75,460106],None),([1189.75,469400],None),
                          ([1193,460105],None),([float('nan'),460105],None),(None,None)):
   with self.subTest(sample=sample):
    label=classify(sample,1124,1190,1192,plan)
    self.assertEqual(label.value if label else None,expected)

 def test_late_client_progress_records_resume_floor_suffix(self):
  plan=TransferPlan(100)
  self.clock.monotonic.side_effect=[1000,1189,1192]  # Start, status poll, after proof read.
  self.driver['milestone']=self.enum.READY_DOWNLOAD
  original=RuntimeError('native E2E bridge timed out')
  def invoke(name,*,deadline,note_failure):
   if name=='updater_status':
    note_failure(self.enum.READY_DOWNLOAD_DEADLINE_NO_READY)
    raise original
  self.driver['invoke']=invoke
  proc=Mock(poll=Mock(return_value=None))
  with tempfile.TemporaryDirectory() as d:
   root=pathlib.Path(d); home=root/'home'; logs=app_logs(home,BUNDLE_ID)
   logs.mkdir(parents=True)
   audit=audit_events(plan)
   write_jsonl(logs/'muninn.jsonl',[audit[0],audit[6],{'event':'updater.download_progress','data':{
    'operation':'download','generation':2,'downloaded':75,'content_length':plan.size}}])
   # The 65s resumed body gives a floor of 1191: after the 1190 deadline but before the read.
   atomic_json(root/TRANSFER_PROOF,{'size':plan.size,'cut':plan.cut,'initial_requests':1,'resume_requests':1,
    'completed':False,'rejected':False,'rejection_reason':None,'resume_checkpoint':'headers',
    RESUME_HEADERS_MONOTONIC:1126})
   with patch('smoke_protocol.read_transfer',wraps=read_transfer) as read:
    with self.assertRaises(RuntimeError) as caught:
     self.driver['_wait_download_ready'](proc,root,plan,home,BUNDLE_ID)
    read.assert_called_once_with(root)
   self.assertIs(caught.exception,original)
   self.driver['_record_failure'](root,self.driver['milestone'],self.driver['deadline_progress'],
                                  self.driver['resume_floor'])
   self.assertEqual((root/'.failure-milestone').read_bytes(),
                    b'ready_download_deadline_client_progress_late client_progress_unknown'
                    b' resume_floor_after_deadline\n')

 def test_deadline_progress_distinguishes_offset_from_a_recent_increase(self):
  for samples, expected in (
      ([(184,185,80)],'UNKNOWN'),
      ([(179,181,70),(182,183,80)],'UNKNOWN'),
      ([(184,185,70),(188,189,80)],'ADVANCED_NEAR_DEADLINE'),
      ([(184,185,70),(189,190,80)],'UNKNOWN'),
      ([(184,185,70),(187,188,80),(188,189,20)],'UNKNOWN'),
      ([(184,185,True),(188,189,80)],'UNKNOWN'),
  ):
   with self.subTest(samples=samples):
    progress=self.driver['_DownloadPollProgress'](100,190)
    for started,received,offset in samples:
     progress.observe({'state':'downloading','downloaded':offset,'content_length':100},started,received)
    self.assertIs(progress.classify(),self.driver['_ClientDeadlineProgress'][expected])

 def test_bridge_distinguishes_its_cap_from_the_shared_deadline(self):
  for deadline,error,label in (
      (5,None,'ready_download_deadline_no_ready'),
      (190,None,'ready_download_bridge'),
      (190,{'error':'private bridge response'},'ready_download_bridge'),
  ):
   with self.subTest(deadline=deadline,error=error), tempfile.TemporaryDirectory() as d:
    root=pathlib.Path(d); result=root/'updater-1.res.json'
    if error: result.write_text(json.dumps(error))
    self.driver['os']=SimpleNamespace(environ={'MUNINN_E2E_DIR':d},replace=pathlib.Path.replace)
    self.clock.monotonic.side_effect=[0,0] if error else [0,min(40,deadline)]
    observed=[]
    with self.assertRaisesRegex(RuntimeError,'command failed' if error else 'bridge timed out'):
     self.driver['bridge']('unused',deadline,note_failure=observed.append)
    self.assertEqual([code.value for code in observed],[label])
    self.assertFalse(result.exists())
    self.assertFalse((root/'updater-1.cmd.json').exists())

 @unittest.skipUnless(shutil.which('bash'),'bash is unavailable')
 def test_wrapper_accepts_refined_codes_but_not_payloads(self):
  handler=(HERE/'run-macos.sh').read_text().split('\ntrap cleanup EXIT\n',1)[0]+'\ntrap cleanup EXIT\n'
  script=handler+'''TMP=$1
milestone=healthy_driver
driver_active=1
MUNINN_UPDATER_SMOKE_KEEP=1
exit 17
'''
  for marker,label in (
      (b'ready_download_transfer_rejected\n','ready_download_transfer_rejected'),
      (b'ready_download_deadline_no_ready\n','ready_download_deadline_no_ready'),
      (b'ready_download_deadline_no_initial\n','ready_download_deadline_no_initial'),
      (b'ready_download_deadline_initial_only\n','ready_download_deadline_initial_only'),
      (b'ready_download_deadline_resume_incomplete\n','ready_download_deadline_resume_incomplete'),
      (b'ready_download_deadline_resume_accepted\n','ready_download_deadline_resume_accepted'),
      (b'ready_download_deadline_resume_headers\n','ready_download_deadline_resume_headers'),
      (b'ready_download_deadline_client_resumed\n','ready_download_deadline_client_resumed'),
      (b'ready_download_deadline_client_progress_early\n','ready_download_deadline_client_progress_early'),
      (b'ready_download_deadline_client_progress_late\n','ready_download_deadline_client_progress_late'),
      (b'ready_download_deadline_client_progress_late client_progress_advanced_near_deadline\n',
       'ready_download_deadline_client_progress_late client_progress_advanced_near_deadline'),
      (b'ready_download_deadline_no_ready client_progress_unknown\n',
       'ready_download_deadline_no_ready client_progress_unknown'),
      (b'ready_download_deadline_client_progress_late client_progress_advanced_near_deadline resume_floor_after_deadline\n',
       'ready_download_deadline_client_progress_late client_progress_advanced_near_deadline resume_floor_after_deadline'),
      (b'ready_download_deadline_no_ready client_progress_unknown resume_floor_after_deadline\n','healthy_driver'),
      (b'ready_download_deadline_client_progress_late client_progress_unknown resume_floor_before_deadline resume_midpoint_cap_after_deadline\n',
       'ready_download_deadline_client_progress_late client_progress_unknown resume_floor_before_deadline resume_midpoint_cap_after_deadline'),
      (b'ready_download_deadline_client_progress_late client_progress_unknown resume_midpoint_cap_after_deadline\n','healthy_driver'),
      (b'ready_download_deadline_no_ready client_progress_unknown private\n','healthy_driver'),
      (b'ready_download_deadline_client_backoff\n','ready_download_deadline_client_backoff'),
      (b'ready_download_deadline_client_complete\n','ready_download_deadline_client_complete'),
      (b'ready_download_deadline_resume_flushed\n','ready_download_deadline_resume_flushed'),
      (b'ready_download_deadline_server_complete\n','ready_download_deadline_server_complete'),
      (b'ready_download_transfer_rejected:private\n','healthy_driver'),
      (b'ready_download_deadline_no_ready\n\x00private','healthy_driver'),
      (b'ready_download_deadline_resume_incomplete\n'+b'x'*64,'healthy_driver'),
  ):
   with self.subTest(marker=marker), tempfile.TemporaryDirectory() as d:
    (pathlib.Path(d)/'.failure-milestone').write_bytes(marker)
    result=subprocess.run(['bash','-c',script,'fixture',d],capture_output=True)
    self.assertEqual((result.returncode,result.stderr),(17,b''))
    self.assertEqual(result.stdout,f'::error title=Native signed updater smoke::{label}\n'.encode())


if __name__=='__main__': unittest.main()
