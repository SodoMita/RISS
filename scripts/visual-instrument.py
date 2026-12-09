# TEMPORARY: add eprintln! tracing to the PR build used by the visual check.
p = 'src/ui/mod.rs'
s = open(p).read()
a = '''        self.poll_workers();
        // Back from an installer'''
assert s.count(a) == 1
s = s.replace(a, '''        ctx.input(|i| {
            let ev: Vec<String> = i
                .events
                .iter()
                .filter(|e| !matches!(e, egui::Event::PointerMoved(_)))
                .map(|e| format!("{e:?}"))
                .collect();
            if !ev.is_empty() {
                eprintln!("[visual] frame events: {}", ev.join(" | ").chars().take(300).collect::<String>());
            }
        });
        self.poll_workers();
        // Back from an installer''')
b = '''            if !gate.should_scan(forced, token, now) {
                return None;
            }'''
assert s.count(b) == 1
s = s.replace(b, '''            let scan = gate.should_scan(forced, token, now);
            eprintln!("[visual] loader job: forced={forced} token={token:?} last={:?} scan={scan}", gate.last_token);
            if !scan {
                return None;
            }''')
c = '''    fn apply_loaded_apps(&mut self, apps: Vec<AppEntry>) {'''
assert s.count(c) == 1
s = s.replace(c, c + '''
        eprintln!("[visual] applying {} apps", apps.len());''')
open(p, 'w').write(s)
