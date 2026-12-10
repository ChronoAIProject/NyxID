import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {randomUUID} from 'node:crypto';
import {test} from 'node:test';
import vm from 'node:vm';

const source = name => readFileSync(new URL(`../resources/machine-browser/${name}.js`, import.meta.url), 'utf8');
const origin = 'https://signin.example';
const request = (field = 'password') => ({nonce: randomUUID(), field, allowed_origins: [origin], expires_at_ms: Date.now() + 20000});

function fixture() {
  let receive;
  const listeners = new Map(), observers = [];
  class Input {
    type = 'password'; isConnected = true; disabled = false; readOnly = false; value = '';
    getClientRects() { return [{}]; }
    select() {}
  }
  const input = new Input();
  const document = {
    activeElement: input, visibilityState: 'visible', hasFocus: () => true,
    addEventListener: (name, callback) => listeners.set(name, callback),
    execCommand: (_command, _ui, value) => { input.value = value; return true; },
  };
  const context = vm.createContext({
    URL, TextEncoder, Date, crypto: {randomUUID}, HTMLInputElement: Input,
    location: {origin}, document,
    window: {addEventListener() {}, removeEventListener() {}},
    MutationObserver: class { constructor(callback) { observers.push(callback); } observe() {} disconnect() {} },
    chrome: {runtime: {id: 'supervised', onMessage: {addListener(callback) { receive = callback; }}}},
  });
  vm.runInContext(source('policy') + '\n' + source('content'), context);
  return {
    input, document, context, listeners, observers,
    call(message, sender = 'supervised') {
      let response;
      receive(message, {id: sender}, value => { response = JSON.parse(JSON.stringify(value)); });
      return response;
    },
  };
}

test('policy requires exact HTTPS origins, bounded values and suitable input kinds', () => {
  const context = vm.createContext({URL, TextEncoder, Date});
  const policy = vm.runInContext(source('policy') + '\nNyxIdFillerPolicy', context);
  assert.equal(policy.validate(request()), null);
  for (const bad of ['http://signin.example', origin + '/', origin + '/login', 'https://user:pass@signin.example']) {
    assert.equal(policy.validate({...request(), allowed_origins: [bad]}), 'origin_mismatch');
  }
  assert.equal(policy.validate({...request(), expires_at_ms: Date.now() - 1}), 'expired');
  assert.equal(policy.validate({...request(), nonce: 'unbound'}), 'invalid_nonce');
  for (const value of ['', 'a\nb', 'a\0b', 'x'.repeat(16385)]) assert.equal(policy.valueAllowed(value), false);
  for (const type of ['text', 'email', 'tel', 'password', 'number', 'hidden', 'file', 'checkbox']) {
    assert.equal(policy.suitable('password', type), type === 'password');
    assert.equal(policy.suitable('username', type), ['text', 'email', 'tel'].includes(type));
    assert.equal(policy.suitable('one_time_code', type), ['text', 'number', 'tel'].includes(type));
  }
});

test('isolated content refuses foreign origins, hidden/wrong fields and foreign senders without typing', () => {
  const f = fixture(), base = request();
  assert.equal(f.call({...base, operation: 'probe'}, 'other-extension'), undefined);
  assert.equal(f.call({...base, allowed_origins: ['https://other.example']}).reason, 'origin_mismatch');
  assert.equal(f.call({...base, allowed_origins: ['https://*.example']}).reason, 'origin_mismatch');
  f.input.type = 'text';
  assert.equal(f.call({...base, operation: 'probe'}).reason, 'wrong_field');
  f.input.type = 'password'; f.document.visibilityState = 'hidden';
  assert.equal(f.call({...base, operation: 'probe'}).reason, 'not_focused');
  assert.equal(f.input.value, '');
});

test('one probed field consumes one nonce, checks focus again and pins passwords against reveal and copy', () => {
  const f = fixture(), base = request(), secret = randomUUID();
  const ready = f.call({...base, operation: 'probe'});
  assert.equal(ready.status, 'ready');
  const filled = f.call({...base, operation: 'fill', token: ready.token, value: secret});
  assert.deepEqual(filled, {status: 'filled', field: 'password', origin});
  assert.equal(f.input.value, secret);
  assert.equal(JSON.stringify(filled).includes(secret), false);
  assert.equal(f.call({...base, operation: 'fill', token: ready.token, value: secret}).reason, 'replayed');
  f.input.type = 'text'; f.observers[0]();
  assert.equal(f.input.type, 'password');
  for (const kind of ['copy', 'cut']) {
    let prevented = false;
    f.listeners.get(kind)({composedPath: () => [f.input], preventDefault() { prevented = true; }, stopImmediatePropagation() {}});
    assert.equal(prevented, true);
  }
  const next = request(), probe = f.call({...next, operation: 'probe'});
  f.document.activeElement = new f.input.constructor();
  assert.equal(f.call({...next, operation: 'fill', token: probe.token, value: secret}).reason, 'focus_changed');
  assert.equal(f.document.activeElement.value, '');
});

test('signed CRX is fresh and its package pin matches the deterministic sources', async () => {
  const {createHash, createPublicKey, verify} = await import('node:crypto');
  const {spawnSync} = await import('node:child_process');
  const {fileURLToPath} = await import('node:url');
  const root = fileURLToPath(new URL('../resources/machine-browser/', import.meta.url));
  const built = spawnSync('python3', ['-c', `import io,sys,zipfile,pathlib
out=io.BytesIO()
with zipfile.ZipFile(out,'w',zipfile.ZIP_DEFLATED) as z:
 for p in sorted(pathlib.Path(sys.argv[1]).glob('*.js'))+[pathlib.Path(sys.argv[1])/'manifest.json']:
  i=zipfile.ZipInfo(p.name,(2026,1,1,0,0,0));i.compress_type=zipfile.ZIP_DEFLATED;i.external_attr=0o100644<<16;z.writestr(i,p.read_bytes())
sys.stdout.buffer.write(out.getvalue())`, root]);
  assert.equal(built.status, 0);
  const crx = readFileSync(new URL('../resources/machine-browser/filler.crx', import.meta.url));
  assert.equal(crx.subarray(0,4).toString(), 'Cr24');
  assert.equal(crx.readUInt32LE(4), 3);
  const headerEnd = 12 + crx.readUInt32LE(8);
  assert.deepEqual(crx.subarray(headerEnd), built.stdout, 'Extension sources changed: run node cli/scripts/package-machine-filler.mjs');
  function fields(bytes) {
    let at=0;
    const variable=()=>{let value=0,shift=0,b;do{assert(at<bytes.length);b=bytes[at++];value+=(b&127)*2**shift;shift+=7;assert(shift<=35);}while(b&128);return value;};
    const result=new Map();
    while(at<bytes.length){const tag=variable();assert.equal(tag&7,2);const size=variable();assert(at+size<=bytes.length);result.set(tag>>>3,bytes.subarray(at,at+size));at+=size;}
    return result;
  }
  const header=fields(crx.subarray(12,headerEnd)), proof=fields(header.get(2)), signed=header.get(10000);
  const key=proof.get(1), digest=createHash('sha256').update(key).digest().subarray(0,16);
  assert.deepEqual(fields(signed).get(1),digest);
  const length=Buffer.alloc(4);length.writeUInt32LE(signed.length);
  assert(verify('sha256',Buffer.concat([Buffer.from('CRX3 SignedData\0'),length,signed,built.stdout]),createPublicKey({key,format:'der',type:'spki'}),proof.get(2)));
  const pin=JSON.parse(readFileSync(new URL('../resources/machine-browser/package.json',import.meta.url)));
  assert.equal(pin.sha256,createHash('sha256').update(crx).digest('hex'));
  assert.equal(pin.extension_id,digest.toString('hex').replace(/[0-9a-f]/g,c=>String.fromCharCode(97+parseInt(c,16))));
  assert.equal(pin.version,JSON.parse(readFileSync(new URL('../resources/machine-browser/manifest.json',import.meta.url))).version);
});

function browserFixture() {
  class Element {
    isConnected = true; disabled = false; readOnly = false; labels = [];
    tagName = 'INPUT'; autocomplete = ''; type = 'text'; id = randomUUID();
    get value() { throw new Error('input values must never be read'); }
    getClientRects() { return [{}]; }
    getBoundingClientRect() { return {left:10,top:10,right:110,bottom:40}; }
    scrollIntoView() {}
    contains(element) { return element === this; }
    closest() { return null; }
    getAttribute(name) { return name === 'aria-label' ? this.id : null; }
    matches(selector) { return selector.includes('input'); }
    focus() { document.activeElement = this; }
    select() {}
  }
  const rows = [new Element(), new Element(), new Element(), new Element()];
  rows[1].type = 'password'; rows[2].autocomplete = 'section-login current-password'; rows[3].autocomplete = 'one-time-code';
  let typed = 0;
  const document = {title: 'Fixture', readyState: 'complete', visibilityState: 'visible', hasFocus: () => true, body: {}, activeElement: rows[0],
    querySelectorAll(selector) { return selector.includes('h1') ? [] : rows; },
    getElementById() {}, createTreeWalker() { return {nextNode() {return null;}}; },
    execCommand() { typed++; return true; },
  };
  document.body.querySelectorAll = document.querySelectorAll;
  document.elementFromPoint = () => document.activeElement;
  let painted = 0;
  const historyMoves = [];
  const history = {
    length: 1,
    back() { historyMoves.push('back'); },
    forward() { historyMoves.push('forward'); },
  };
  const context = vm.createContext({document, history, crypto:{randomUUID}, HTMLInputElement:Element, HTMLSelectElement:class {},
    TextEncoder, NodeFilter:{SHOW_TEXT:4}, location:{href:origin}, getComputedStyle:()=>({}),
    setTimeout, clearTimeout, requestAnimationFrame:callback=>{painted++;queueMicrotask(callback);},
    innerWidth:1280,innerHeight:720,outerWidth:1280,outerHeight:800,devicePixelRatio:1,screenX:0,screenY:0,scrollX:0,scrollY:0,
    Event:class {}, window:{},
  });
  vm.runInContext(source('browser-actions'), context);
  return {api:context.NyxIdBrowser, rows, document, history, historyMoves, typed:()=>typed, painted:()=>painted};
}

function selectFixture(optionSpecs, {selectedIndex = 0, multiple = false, size = 0} = {}) {
  class FakeEvent {
    constructor(type, init = {}) {
      this.type = type;
      this.bubbles = Boolean(init.bubbles);
    }
  }
  class FakeOption {
    constructor(spec) {
      this.label = spec.label ?? spec.value;
      this.value = spec.value;
      this.disabled = Boolean(spec.disabled);
      this.hidden = Boolean(spec.hidden);
      this.optgroupDisabled = Boolean(spec.optgroupDisabled);
      this.optgroupHidden = Boolean(spec.optgroupHidden);
      this.displayNone = Boolean(spec.displayNone);
    }
    closest(sel) {
      if (sel === 'optgroup[disabled]' && this.optgroupDisabled) return {};
      if (sel === 'optgroup[hidden]' && this.optgroupHidden) return {};
      return null;
    }
  }
  class FakeSelect {
    isConnected = true; disabled = false; tagName = 'SELECT'; name = 'priority'; id = 'priority';
    labels = []; listeners = new Map();
    constructor(specs) {
      this.options = specs.map(spec => new FakeOption(spec));
      this.selectedIndex = selectedIndex;
      this.multiple = multiple;
      this.size = size;
    }
    get value() {
      return this.options[this.selectedIndex]?.value ?? '';
    }
    set value(next) {
      // Mirrors HTMLSelectElement.value setter: picks the first matching option, even if disabled.
      const idx = this.options.findIndex(o => o.value === next);
      this.selectedIndex = idx;
    }
    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, new Set());
      this.listeners.get(type).add(fn);
    }
    removeEventListener(type, fn) {
      this.listeners.get(type)?.delete(fn);
    }
    dispatchEvent(event) {
      for (const fn of Array.from(this.listeners.get(event.type) || [])) fn.call(this, event);
      return true;
    }
    getClientRects() { return [{}]; }
    getBoundingClientRect() { return {left: 10, top: 10, right: 180, bottom: 40}; }
    scrollIntoView() {}
    contains(element) { return element === this; }
    closest() { return null; }
    getAttribute(name) { return name === 'aria-label' ? 'Priority' : null; }
    matches(sel) { return sel.includes('select'); }
    focus() { document.activeElement = this; }
  }
  const select = new FakeSelect(optionSpecs);
  const rows = [select];
  const document = {
    title: 'Priority fixture', readyState: 'complete', visibilityState: 'visible',
    hasFocus: () => true, body: {}, activeElement: null,
    querySelectorAll(sel) { return sel.includes('h1') ? [] : rows; },
    getElementById() {}, createTreeWalker() { return {nextNode() { return null; }}; },
    elementFromPoint: () => select,
  };
  document.body.querySelectorAll = document.querySelectorAll;
  const context = vm.createContext({
    document, history: {length: 1}, crypto: {randomUUID},
    HTMLInputElement: class {}, HTMLSelectElement: FakeSelect,
    TextEncoder, NodeFilter: {SHOW_TEXT: 4}, location: {href: origin},
    getComputedStyle: el => ({display: el?.displayNone ? 'none' : 'block'}),
    setTimeout, clearTimeout, requestAnimationFrame: cb => queueMicrotask(cb),
    innerWidth: 1280, innerHeight: 720, outerWidth: 1280, outerHeight: 800,
    devicePixelRatio: 1, screenX: 0, screenY: 0, scrollX: 0, scrollY: 0,
    Event: FakeEvent, window: {},
  });
  vm.runInContext(source('browser-actions'), context);
  const stepNativePopup = steps => {
    // Models Chromium's native <select> popup keyboard traversal: HOME jumps to
    // the first enabled, visible option and each DOWN skips disabled/hidden options.
    const navigable = select.options.filter(
      o => !o.disabled && !o.optgroupDisabled && !o.hidden && !o.optgroupHidden && !o.displayNone,
    );
    assert(navigable.length > 0);
    const chosen = navigable[Math.min(steps, navigable.length - 1)];
    const nextIdx = select.options.indexOf(chosen);
    const changed = nextIdx !== select.selectedIndex;
    select.selectedIndex = nextIdx;
    if (changed) {
      select.dispatchEvent(new FakeEvent('input', {bubbles: true}));
      select.dispatchEvent(new FakeEvent('change', {bubbles: true}));
    }
  };
  return {api: context.NyxIdBrowser, select, document, FakeEvent, stepNativePopup};
}

test('browser refs remain stable, protected inputs cannot be typed or read, and snapshots are bounded', async () => {
  const f = browserFixture();
  const first = f.api.snapshot(), second = f.api.snapshot();
  assert.equal(first.elements[0].ref, second.elements[0].ref);
  assert(!JSON.stringify(first).includes('value'));
  for (const row of first.elements.slice(1)) {
    assert.equal(row.protected,true);
    await assert.rejects(f.api.act({action:'type',ref:row.ref,text:'forbidden'}), /protected_input/);
  }
  assert.equal(f.typed(),0);
  f.rows[0].isConnected=false;
  await assert.rejects(f.api.act({action:'click',ref:first.elements[0].ref}), /stale_ref/);
  await assert.rejects(f.api.act({action:'evaluate',expression:'document.cookie'}), /action_not_supported/);
  for(let n=0;n<100;n++) { const row=new f.rows[0].constructor(); row.id='long label '.repeat(50); f.rows.push(row); }
  assert(Buffer.byteLength(JSON.stringify(f.api.snapshot()))<=6000);
});

test('trusted keyboard preparation confirms focus and presentation without reading field values', async () => {
  const fixture=browserFixture();
  const ref=fixture.api.snapshot().elements[0].ref;
  fixture.document.activeElement=fixture.rows[1];
  const prepared=await fixture.api.act({action:'_prepare',input_action:'type',ref,text:'ordinary text'});
  assert.equal(prepared.focused,true);
  assert.equal(fixture.document.activeElement,fixture.rows[0]);
  assert.equal(fixture.painted(),2);
  assert.equal(fixture.typed(),0,'preflight does not dispatch input');
});

test('trusted keyboard preparation reports focused false when browser chrome holds OS focus', async () => {
  const fixture=browserFixture();
  const ref=fixture.api.snapshot().elements[0].ref;
  fixture.document.hasFocus=()=>false;
  const omnibox=await fixture.api.act({action:'_prepare',input_action:'type',ref,text:'approved 42'});
  assert.equal(fixture.document.activeElement,fixture.rows[0]);
  assert.equal(omnibox.focused,false,'activeElement inside an unfocused document must not skip OS focus transfer');
  assert.equal(omnibox.text_entry,true);
  fixture.document.hasFocus=()=>true;
  fixture.document.visibilityState='hidden';
  const hidden=await fixture.api.act({action:'_prepare',input_action:'type',ref,text:'approved 42'});
  assert.equal(hidden.focused,false,'hidden documents must not report keyboard focus');
  // Submit inputs and buttons/links must never be classified as text_entry.
  fixture.document.visibilityState='visible';
  const submit=new fixture.rows[0].constructor();
  submit.type='submit';
  const button={...new fixture.rows[0].constructor(),tagName:'BUTTON',type:'button',
    getClientRects:()=>[{}],getBoundingClientRect:()=>({left:10,top:10,right:110,bottom:40}),
    scrollIntoView(){},contains(e){return e===this;},closest(s){return s.includes('button')?this:null;},
    getAttribute(){return 'Record ticket';},matches(s){return s.includes('button');},
    focus(){fixture.document.activeElement=this;}};
  fixture.rows.push(submit,button);
  const snap=fixture.api.snapshot();
  const submitPrep=await fixture.api.act({action:'_prepare',input_action:'press',ref:snap.elements[4].ref,key:'Enter'});
  assert.equal(submitPrep.text_entry,false);
  const buttonPrep=await fixture.api.act({action:'_prepare',input_action:'press',ref:snap.elements[5].ref,key:'Enter'});
  assert.equal(buttonPrep.text_entry,false);
});

test('content history action traverses session history only when entries exist', async () => {
  const fixture=browserFixture();
  const plain=value=>JSON.parse(JSON.stringify(value));
  assert.deepEqual(plain(await fixture.api.act({action:'_history',direction:'back'})),{moved:false,length:1});
  assert.deepEqual(fixture.historyMoves,[]);
  fixture.history.length=3;
  assert.deepEqual(plain(await fixture.api.act({action:'_history',direction:'back'})),{moved:true,length:3});
  assert.deepEqual(plain(await fixture.api.act({action:'_history',direction:'forward'})),{moved:true,length:3});
  assert.deepEqual(fixture.historyMoves,['back','forward']);
});

test('select computes enabled option index with disabled options before target (#3387)', async () => {
  const f = selectFixture([
    {value: 'Normal'},
    {value: 'Retired', disabled: true},
    {value: 'High'},
    {value: 'Urgent'},
  ]);
  const snap = f.api.snapshot();
  const ref = snap.elements[0].ref;
  const prepared = await f.api.act({action: '_prepare', input_action: 'select', ref, value: 'High'});
  assert.equal(prepared.option, 1, 'enabled index must skip disabled option before High');
  assert.equal(snap.elements[0].options[1].disabled, true);
  assert.equal(snap.elements[0].options[2].disabled, undefined);
  assert.equal(prepared.already_selected, false);
  assert.equal(typeof prepared.select_token, 'string');
  f.stepNativePopup(prepared.option);
  assert.equal(f.select.value, 'High');
  assert.equal(f.select.selectedIndex, 2);
  const verified = await f.api.act({
    action: '_verify_select', ref, select_token: prepared.select_token, finish: true,
  });
  assert.equal(verified.matched, true);
  assert.equal(verified.value_matched, true);
  assert.equal(verified.input_fired, true);
  assert.equal(verified.change_fired, true);

  // Disabled placeholder first, plus disabled optgroup and hidden option before target.
  const f2 = selectFixture([
    {value: '', label: 'Choose...', disabled: true},
    {value: 'Normal'},
    {value: 'Retired', optgroupDisabled: true},
    {value: 'Hidden', hidden: true},
    {value: 'Invisible', displayNone: true},
    {value: 'High'},
    {value: 'Urgent'},
  ], {selectedIndex: 0});
  const ref2 = f2.api.snapshot().elements[0].ref;
  const prepNormal = await f2.api.act({action: '_prepare', input_action: 'select', ref: ref2, value: 'Normal'});
  assert.equal(prepNormal.option, 0);
  assert.equal(prepNormal.already_selected, false);
  f2.stepNativePopup(prepNormal.option);
  assert.equal(f2.select.value, 'Normal');
  const verNormal = await f2.api.act({
    action: '_verify_select', ref: ref2, select_token: prepNormal.select_token, finish: true,
  });
  assert.equal(verNormal.matched, true);

  const prepHigh = await f2.api.act({action: '_prepare', input_action: 'select', ref: ref2, value: 'High'});
  assert.equal(prepHigh.option, 1);
  f2.stepNativePopup(prepHigh.option);
  assert.equal(f2.select.value, 'High');
  const verHigh = await f2.api.act({
    action: '_verify_select', ref: ref2, select_token: prepHigh.select_token, finish: true,
  });
  assert.equal(verHigh.matched, true);
});

test('select handles disabled options after target and selects enabled duplicate over disabled one', async () => {
  const f = selectFixture([
    {value: 'Normal'},
    {value: 'High'},
    {value: 'Retired', disabled: true},
    {value: 'Urgent'},
  ]);
  const ref = f.api.snapshot().elements[0].ref;
  const prepHigh = await f.api.act({action: '_prepare', input_action: 'select', ref, value: 'High'});
  assert.equal(prepHigh.option, 1);
  f.stepNativePopup(prepHigh.option);
  assert.equal(f.select.value, 'High');
  const verHigh = await f.api.act({
    action: '_verify_select', ref, select_token: prepHigh.select_token, finish: true,
  });
  assert.equal(verHigh.matched, true);

  const prepUrgent = await f.api.act({action: '_prepare', input_action: 'select', ref, value: 'Urgent'});
  assert.equal(prepUrgent.option, 2);
  f.stepNativePopup(prepUrgent.option);
  assert.equal(f.select.value, 'Urgent');
  const verUrgent = await f.api.act({
    action: '_verify_select', ref, select_token: prepUrgent.select_token, finish: true,
  });
  assert.equal(verUrgent.matched, true);

  // Duplicate value where the first copy is disabled: dom_fallback must pick the enabled option.
  const dup = selectFixture([
    {value: 'High', label: 'High (old)', disabled: true},
    {value: 'Normal'},
    {value: 'High', label: 'High'},
  ], {selectedIndex: 1});
  const dupRef = dup.api.snapshot().elements[0].ref;
  await dup.api.act({action: 'select', ref: dupRef, value: 'High'});
  assert.equal(dup.select.selectedIndex, 2);
  assert.equal(dup.select.options[dup.select.selectedIndex].disabled, false);
});

test('select refuses disabled option targets without mutating value or firing events', async () => {
  const f = selectFixture([
    {value: 'Normal'},
    {value: 'Retired', disabled: true},
    {value: 'Legacy', optgroupDisabled: true},
    {value: 'High'},
  ]);
  const fired = [];
  f.select.addEventListener('input', () => fired.push('input'));
  f.select.addEventListener('change', () => fired.push('change'));
  const ref = f.api.snapshot().elements[0].ref;

  for (const disabledValue of ['Retired', 'Legacy']) {
    await assert.rejects(
      f.api.act({action: '_prepare', input_action: 'select', ref, value: disabledValue}),
      /invalid_option: option is disabled/,
    );
    await assert.rejects(
      f.api.act({action: 'select', ref, value: disabledValue}),
      /invalid_option: option is disabled/,
    );
  }
  assert.equal(f.select.value, 'Normal');
  assert.equal(f.select.selectedIndex, 0);
  assert.deepEqual(fired, []);
});

test('select verification fails when value mismatches or input/change events do not fire', async () => {
  const f = selectFixture([
    {value: 'Normal'},
    {value: 'Retired', disabled: true},
    {value: 'High'},
    {value: 'Urgent'},
  ]);
  const ref = f.api.snapshot().elements[0].ref;

  // Wrong option selected (e.g. Urgent instead of High): matched must be false.
  const prepMismatch = await f.api.act({action: '_prepare', input_action: 'select', ref, value: 'High'});
  f.stepNativePopup(2); // lands on Urgent instead of High
  assert.equal(f.select.value, 'Urgent');
  const verMismatch = await f.api.act({
    action: '_verify_select', ref, select_token: prepMismatch.select_token, finish: true,
  });
  assert.equal(verMismatch.matched, false);
  assert.equal(verMismatch.value_matched, false);
  assert.equal(verMismatch.input_fired, true);
  assert.equal(verMismatch.change_fired, true);

  // Value changed without firing input/change: matched must be false.
  f.select.selectedIndex = 0;
  const prepNoEvents = await f.api.act({action: '_prepare', input_action: 'select', ref, value: 'High'});
  f.select.selectedIndex = 2; // direct mutation, no events
  const verNoEvents = await f.api.act({
    action: '_verify_select', ref, select_token: prepNoEvents.select_token, finish: true,
  });
  assert.equal(verNoEvents.matched, false);
  assert.equal(verNoEvents.value_matched, true);
  assert.equal(verNoEvents.input_fired, false);
  assert.equal(verNoEvents.change_fired, false);

  // Only input fired (missing change): matched must be false.
  f.select.selectedIndex = 0;
  const prepOnlyInput = await f.api.act({action: '_prepare', input_action: 'select', ref, value: 'High'});
  f.select.selectedIndex = 2;
  f.select.dispatchEvent(new f.FakeEvent('input', {bubbles: true}));
  const verOnlyInput = await f.api.act({
    action: '_verify_select', ref, select_token: prepOnlyInput.select_token, finish: true,
  });
  assert.equal(verOnlyInput.matched, false);
  assert.equal(verOnlyInput.value_matched, true);
  assert.equal(verOnlyInput.input_fired, true);
  assert.equal(verOnlyInput.change_fired, false);

  // Already-selected enabled option confirms without requiring a no-op change event.
  const prepSame = await f.api.act({action: '_prepare', input_action: 'select', ref, value: 'High'});
  assert.equal(prepSame.already_selected, true);
  const verSame = await f.api.act({
    action: '_verify_select', ref, select_token: prepSame.select_token, finish: true,
  });
  assert.equal(verSame.matched, true);
  assert.equal(verSame.already_selected, true);

  // dom_fallback refuses if a page change handler reverts the selected value.
  f.select.selectedIndex = 0;
  f.select.addEventListener('change', () => { f.select.selectedIndex = 0; });
  await assert.rejects(
    f.api.act({action: 'select', ref, value: 'High'}),
    /select_not_applied/,
  );
});

test('browser background routes _verify_select to target frame and refuses cleanly on channel failure', async () => {
  const tab = {id: 12, title: 'Fixture', url: origin, active: true, windowId: 1};
  let failNext = false;
  const seen = [];
  const chrome = {
    windows: {update: async () => {}},
    webNavigation: {getAllFrames: async () => [{frameId: 0, parentFrameId: -1}, {frameId: 7, parentFrameId: 0}]},
    tabs: {
      query: async () => [tab],
      get: async () => tab,
      update: async () => tab,
      sendMessage: async (_tab, request, {frameId}) => {
        seen.push({action: request.action, frameId, ref: request.ref, token: request.select_token});
        if (failNext) throw new Error('frame detached');
        return {status: 'ok', snapshot: {matched: true, value_matched: true, input_fired: true, change_fired: true}};
      },
    },
  };
  const context = vm.createContext({chrome, URL, TextEncoder, Date, crypto: {randomUUID}, setTimeout: cb => cb()});
  const api = vm.runInContext(source('browser-background') + '\nNyxIdBrowserBackground', context);

  const ok = await api.perform({action: '_verify_select', ref: 'f7:sel1', select_token: 'tok-1', finish: true});
  assert.equal(ok.status, 'ok');
  assert.equal(ok.matched, true);
  assert.deepEqual(seen[0], {action: '_verify_select', frameId: 7, ref: 'sel1', token: 'tok-1'});

  failNext = true;
  const failed = await api.perform({action: '_verify_select', ref: 'f7:sel1', select_token: 'tok-2', finish: true});
  assert.equal(failed.status, 'refused');
  assert.match(failed.reason, /^select_not_applied:/);
});

test('partially visible tall frames retain their visible intersection', () => {
  const fixture=browserFixture();
  const frame={clientLeft:0,clientTop:0,clientWidth:800,clientHeight:1600,offsetWidth:800,offsetHeight:1600,
    getBoundingClientRect:()=>({left:10,top:-1200,width:800,height:1600})};
  fixture.document.activeElement=frame;
  const point=fixture.api.framePoint(frame,{x:400,y:800,width:800,height:1600,
    visible_rect:{left:0,top:0,right:800,bottom:1600}});
  assert.equal(point.x,410);assert.equal(point.y,200);
  assert.equal(point.visible_rect.top,0);assert.equal(point.visible_rect.bottom,400);
});

test('browser navigation waits for a loaded document and never replays a click whose response is lost', async () => {
  let clicks=0, snapshots=0, polls=0;
  const tab={id:12,title:'Fixture',url:origin,active:true};
  const chrome={webNavigation:{getAllFrames:async()=>[{frameId:0,parentFrameId:-1}]},tabs:{
    query:async()=>[tab], get:async()=>({...tab,status:++polls===1?'loading':'complete'}),
    update:async()=>tab,
    sendMessage:async(_id,request)=>{
      if(request.action==='click'){clicks++;throw new Error('document replaced');}
      snapshots++;return {status:'ok',snapshot:{text:'new document',ready:'complete'}};
    },
  }};
  const context=vm.createContext({chrome,URL,TextEncoder,Date,setTimeout:callback=>callback()});
  const api=vm.runInContext(source('browser-background')+'\nNyxIdBrowserBackground',context);
  const result=await api.perform({action:'click',ref:'old'});
  assert.equal(clicks,1);assert.equal(snapshots,1);assert.equal(polls,2);
  assert.equal(result.status,'ok');assert.equal(result.snapshot.tab_id,'12');
  assert.equal(result.snapshot.tabs[0].id,'12');
  await assert.rejects(api.perform({action:'navigate',url:'file:///etc/passwd'}),/invalid_url/);
});

test('back and forward restore direct-navigate history and refuse cleanly without browser_unavailable', async () => {
  function eventBus() {
    const handlers=new Set();
    return {
      addListener(fn){handlers.add(fn);},
      removeListener(fn){handlers.delete(fn);},
      emit(...args){for(const fn of Array.from(handlers))fn(...args);},
      size:()=>handlers.size,
    };
  }
  const onBeforeNavigate=eventBus(), onCommitted=eventBus(), onHistoryStateUpdated=eventBus(),
    onReferenceFragmentUpdated=eventBus(), onErrorOccurred=eventBus(), onUpdated=eventBus();
  const pages={
    'http://127.0.0.1:4100/queue':{title:'Shift queue',text:'Shift queue',doc:'doc-queue'},
    'http://127.0.0.1:4100/ticket':{title:'Ticket 100',text:'Ticket 100',doc:'doc-ticket'},
    'about:blank':{title:'about:blank',text:'',doc:'doc-blank',noScript:true},
  };
  let stack=['about:blank'], index=0, goBackCalls=0, goForwardCalls=0;
  const tab=()=>({id:12,url:stack[index],title:pages[stack[index]].title,active:true,status:'complete'});
  const chrome={
    webNavigation:{
      onBeforeNavigate,onCommitted,onHistoryStateUpdated,onReferenceFragmentUpdated,onErrorOccurred,
      getAllFrames:async()=>[{frameId:0,parentFrameId:-1,documentId:pages[stack[index]].doc}],
    },
    tabs:{
      onUpdated,
      query:async()=>[tab()],
      get:async()=>tab(),
      update:async(_id,{url})=>{
        stack=stack.slice(0,index+1);stack.push(url);index=stack.length-1;return tab();
      },
      goBack:async()=>{
        goBackCalls++;
        // Model Chromium's History Manipulation Intervention on direct navigates.
        throw new Error('Cannot find a next page in history.');
      },
      goForward:async()=>{
        goForwardCalls++;
        throw new Error('Cannot find a next page in history.');
      },
      sendMessage:async(_id,request)=>{
        const current=pages[stack[index]];
        if(current.noScript)throw new Error('Could not establish connection.');
        if(request.action==='_history'){
          if(stack.length<=1)return {status:'ok',snapshot:{moved:false,length:1}};
          const next=index+(request.direction==='back'?-1:1);
          if(next>=0&&next<stack.length){
            index=next;
            const targetUrl=stack[index];
            queueMicrotask(()=>{
              onBeforeNavigate.emit({tabId:12,frameId:0,url:targetUrl});
              onCommitted.emit({tabId:12,frameId:0,url:targetUrl});
            });
          }
          return {status:'ok',snapshot:{moved:true,length:stack.length}};
        }
        return {status:'ok',snapshot:{url:stack[index],title:current.title,text:current.text,ready:'complete',elements:[],headings:[],total:0,more:{elements:false,text:false}}};
      },
    },
  };
  const context=vm.createContext({chrome,URL,TextEncoder,Date,setTimeout:(cb)=>setTimeout(cb,0),clearTimeout});
  const api=vm.runInContext(source('browser-background')+'\nNyxIdBrowserBackground',context);

  const nav1=await api.perform({action:'navigate',url:'http://127.0.0.1:4100/queue'});
  assert.equal(nav1.status,'ok');assert.equal(nav1.snapshot.url,'http://127.0.0.1:4100/queue');
  const nav2=await api.perform({action:'navigate',url:'http://127.0.0.1:4100/ticket'});
  assert.equal(nav2.status,'ok');assert.equal(nav2.snapshot.url,'http://127.0.0.1:4100/ticket');

  const back1=await api.perform({action:'back'});
  assert.equal(back1.status,'ok',JSON.stringify(back1));
  assert.equal(back1.snapshot.url,'http://127.0.0.1:4100/queue');
  assert.equal(back1.snapshot.title,'Shift queue');
  assert.equal(goBackCalls,0,'direct-navigate back uses session history instead of UI goBack');

  const fwd1=await api.perform({action:'forward'});
  assert.equal(fwd1.status,'ok',JSON.stringify(fwd1));
  assert.equal(fwd1.snapshot.url,'http://127.0.0.1:4100/ticket');

  // Forward at end of history refuses with a history-specific reason, never browser_unavailable.
  const fwdEnd=await api.perform({action:'forward'});
  assert.equal(fwdEnd.status,'refused',JSON.stringify(fwdEnd));
  assert.match(fwdEnd.reason,/^no_forward_history/);
  assert.notEqual(fwdEnd.reason,'browser_unavailable');
  assert.equal(fwdEnd.snapshot.url,'http://127.0.0.1:4100/ticket');

  // Multi-entry tab already at index 0 refuses back cleanly when no navigation occurs.
  stack=['http://127.0.0.1:4100/queue','http://127.0.0.1:4100/ticket'];index=0;
  const startBack=await api.perform({action:'back'});
  assert.equal(startBack.status,'refused',JSON.stringify(startBack));
  assert.match(startBack.reason,/^no_back_history/);
  assert.equal(startBack.snapshot.url,'http://127.0.0.1:4100/queue');

  // Single-entry tab refuses back immediately with no_back_history and a live snapshot.
  stack=['http://127.0.0.1:4100/queue'];index=0;
  const noBack=await api.perform({action:'back'});
  assert.equal(noBack.status,'refused',JSON.stringify(noBack));
  assert.match(noBack.reason,/^no_back_history/);
  assert.equal(noBack.snapshot.url,'http://127.0.0.1:4100/queue');

  // Non-script page (e.g. about:blank / error page) falls back to chrome.tabs.goBack
  // and turns missing-history errors into no_back_history, never browser_unavailable.
  stack=['about:blank'];index=0;
  const blankBack=await api.perform({action:'back'});
  assert.equal(blankBack.status,'refused',JSON.stringify(blankBack));
  assert.match(blankBack.reason,/^no_back_history/);
  assert.equal(goBackCalls,1);

  // Non-script page with a real forward entry still traverses through chrome.tabs.goForward.
  stack=['about:blank','http://127.0.0.1:4100/queue'];index=0;
  chrome.tabs.goForward=async()=>{
    goForwardCalls++;
    index=1;
    queueMicrotask(()=>{
      onBeforeNavigate.emit({tabId:12,frameId:0,url:stack[1]});
      onCommitted.emit({tabId:12,frameId:0,url:stack[1]});
    });
  };
  const blankFwd=await api.perform({action:'forward'});
  assert.equal(blankFwd.status,'ok',JSON.stringify(blankFwd));
  assert.equal(blankFwd.snapshot.url,'http://127.0.0.1:4100/queue');
  assert.equal(goForwardCalls,1);
  assert.equal(onBeforeNavigate.size(),0,'listeners cleaned up');
  assert.equal(onCommitted.size(),0,'listeners cleaned up');
  assert.equal(onUpdated.size(),0,'listeners cleaned up');
});

test('large pages paginate every element and queries narrow labels without reading values', () => {
  const f=browserFixture();const Input=f.rows[0].constructor;f.rows.splice(0);
  for(let n=0;n<500;n++){const row=new Input();row.id=`Row ${String(n).padStart(3,'0')}`;f.rows.push(row);}
  let offset=0;const refs=[];
  do {
    const page=f.api.snapshot({offset});
    assert(Buffer.byteLength(JSON.stringify(page))<=6000);
    assert(page.elements.length>0);refs.push(...page.elements.map(e=>e.ref));
    if(!page.more.elements)break;
    assert(page.next_offset>offset);offset=page.next_offset;
  } while(offset<500);
  assert.equal(refs.length,500);assert.equal(new Set(refs).size,500);
  const filtered=f.api.snapshot({query:{role:'textbox',label:'Row 499'}});
  assert.equal(filtered.elements.length,1);assert.equal(filtered.elements[0].label,'Row 499');
});

test('visible frames aggregate with prefixed refs, route actions, and preserve pagination bounds', async () => {
  const tab={id:12,title:'Frames',url:origin,active:true,status:'complete'};
  const calls=[];
  const chrome={windows:{update:async()=>{}},webNavigation:{getAllFrames:async()=>Array.from({length:12},(_,i)=>({frameId:i,parentFrameId:i?0:-1}))},tabs:{
    query:async()=>[tab],get:async()=>tab,update:async()=>tab,
    sendMessage:async(_tab,request,{frameId})=>{
      calls.push({request,frameId});
      if(request.action==='_visibility')return {visible:true,point:{x:10,y:10,width:100,height:100}};
      if(request.action==='_frame_parent')return {status:'ok',point:request.point};
      if(request.action==='_frame_signal'||request.action==='_frame_assert')return {status:'ok'};
      if(request.action==='click')return {status:'ok'};
      if(request.action==='type')return {status:'refused',reason:'protected_input'};
      const count=100,offset=request.offset||0;
      return {snapshot:{url:origin+'/frame'+frameId,title:'Frame',ready:'complete',headings:['Heading'],text:'visible '.repeat(190),total:count,
        more:{elements:offset+60<count,text:true},elements:Array.from({length:Math.max(0,Math.min(60,count-offset))},(_,i)=>({ref:`item${offset+i}`,label:`Frame ${frameId} row ${offset+i}`}))}};
    },
  }};
  const context=vm.createContext({chrome,URL,TextEncoder,Date,crypto:{randomUUID},setTimeout:callback=>callback()});
  const api=vm.runInContext(source('browser-background')+'\nNyxIdBrowserBackground',context);
  const first=await api.perform({action:'snapshot'});
  assert(first.snapshot.more.elements);assert(first.snapshot.more.text);
  assert(first.snapshot.frames.length>1);assert(first.snapshot.elements.every(e=>e.ref.startsWith('f0:')),'do not skip a truncated frame tail');
  assert(Buffer.byteLength(JSON.stringify(first))<=9000);
  const next=await api.perform({action:'snapshot',offset:100});
  assert(next.snapshot.elements[0].ref.startsWith('f1:'));
  const scoped=await api.perform({action:'snapshot',scope:'f3:item1'});
  assert(scoped.snapshot.elements.every(e=>e.ref.startsWith('f3:')));
  await api.perform({action:'click',ref:'f7:item2'});
  assert(calls.some(c=>c.frameId===7&&c.request.action==='click'&&c.request.ref==='item2'));
  const protected_=await api.perform({action:'type',ref:'f7:secret',text:'never'});
  assert.equal(protected_.reason,'protected_input');
});

test('a spoofed frame rendezvous cannot redirect trusted input into a sibling', async () => {
  const tab={id:1,url:origin,windowId:1};const seen=[];
  const chrome={windows:{update:async()=>{}},webNavigation:{getAllFrames:async()=>[{frameId:0,parentFrameId:-1},{frameId:7,parentFrameId:0}]},tabs:{
    query:async()=>[tab],update:async()=>tab,
    sendMessage:async(_tab,request,{frameId})=>{
      seen.push([request.action,frameId]);
      if(request.action==='_prepare')return {status:'ok',snapshot:{point:{x:10,y:10,width:100,height:100}}};
      if(request.action==='_frame_parent')return {status:'ok',index:3,point:request.point};
      if(request.action==='_frame_assert'){assert.equal(frameId,7);assert.equal(request.index,3);return {status:'refused'};}
      return {status:'ok'};
    },
  }};
  const context=vm.createContext({chrome,URL,TextEncoder,Date,crypto:{randomUUID},setTimeout:callback=>callback()});
  const api=vm.runInContext(source('browser-background')+'\nNyxIdBrowserBackground',context);
  const result=await api.perform({action:'_prepare',input_action:'click',ref:'f7:button'});
  assert.equal(result.status,'refused');assert.equal(result.reason,'overlay_mismatch');
  assert(seen.some(([action])=>action==='_frame_assert'));
  assert(!seen.some(([action])=>action==='click'));
});


function nativeFixture() {
  const events = {}, timers = [], ports = [];
  let failures = 0;
  const event = name => ({addListener(callback) { events[name] = callback; }});
  const context = vm.createContext({
    importScripts() {}, Date, Map,
    setTimeout(callback, ms) { timers.push({callback,ms}); return timers.length; },
    chrome: {
      management: {async getSelf() { if(failures-- > 0)throw new Error('temporary failure');return {installType:'admin',mayDisable:false}; }},
      runtime: {
        id:'pinned', onStartup:event('startup'), onInstalled:event('installed'),
        connectNative(name) {
          assert.equal(name,'dev.nyxid.machine_filler');
          const sent=[];
          const port = {sent,onDisconnect:event(`disconnect${ports.length}`),onMessage:event(`message${ports.length}`),postMessage(message) { sent.push(message); }};
          ports.push(port);return port;
        },
      },
    },
  });
  vm.runInContext(source('background'),context);
  return {events,timers,ports,failNext(count) { failures=count; }};
}
const flushNative = () => new Promise(setImmediate);
const incomingNative = () => ({operation:'browser',nonce:randomUUID(),expires_at_ms:Date.now()-1});

test('MV3 wake listeners keep one native port and inbound messages reset reconnect backoff', async () => {
  const {events,timers,ports}=nativeFixture();
  assert.equal(typeof events.startup,'function','listener registration must be synchronous');
  assert.equal(typeof events.installed,'function');
  events.startup();events.installed();await flushNative();
  assert.equal(ports.length,1,'top-level and startup/install must not duplicate connections');
  for(let i=0;i<8;i++){
    await events[`message${i}`](incomingNative());
    events[`disconnect${i}`]();assert.equal(timers.length,1);
    const timer=timers.shift();assert.equal(timer.ms,500);
    timer.callback();await flushNative();assert.equal(ports.length,i+2);
  }
  events.startup();await flushNative();assert.equal(ports.length,9);
});

test('asynchronous native-host failures after hello back off to 4 seconds until an inbound message', async () => {
  const f=nativeFixture(), {events,timers,ports}=f;
  await flushNative();
  // connectNative and postMessage both succeed; the actual connection failure
  // arrives later through onDisconnect, as with an unreachable filler.sock.
  for(const [i,ms] of [500,1000,2000,4000,4000,4000].entries()){
    assert.equal(ports[i].sent[0].type,'hello');
    events[`disconnect${i}`]();assert.equal(timers.length,1);
    const timer=timers.shift();assert.equal(timer.ms,ms);
    timer.callback();await flushNative();assert.equal(ports.length,i+2);
  }
  await events.message6(incomingNative());
  events.disconnect6();assert.equal(timers[0].ms,500,'a proven connection resets the backoff');
  // Synchronous failures also keep backing off; neither failure path resets it.
  f.failNext(6);
  for(const ms of [500,1000,2000,4000,4000,4000,4000]){
    const timer=timers.shift();assert.equal(timer.ms,ms);
    timer.callback();await flushNative();
  }
  events.disconnect7();assert.equal(timers.shift().ms,4000,'hello alone never resets the backoff');
});
