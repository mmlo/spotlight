# Guia de Criação de Plugins para o Spotlight (Pronto para Agentes de IA)

Este documento foi estruturado para que **qualquer pessoa** consiga criar um plugin nativo do Spotlight rapidamente com o auxílio de um **agente de IA** (Antigravity, Claude, Cursor, Codex, etc.), sem precisar ler o código-fonte do Spotlight antes.

> **Como usar com seu agente de IA:** anexe ou referencie este arquivo (`docs/creating-plugins-with-ai.md`) no prompt e use o [template de prompt](#prompt-pronto-para-usar-com-agente-de-ia) abaixo.

---

## 1. Visão Geral da Arquitetura

Cada plugin nativo do Spotlight é um **processo separado** que:

1. Expõe a interface D-Bus `org.freedesktop.Spotlight.Plugin1` no **session bus**.
2. É descoberto por um **manifesto `.json`** em `$XDG_DATA_HOME/spotlight/plugins/*.json` (padrão `~/.local/share/spotlight/plugins/*.json`) ou `$XDG_DATA_DIRS/spotlight/plugins/*.json`.
3. Responde a consultas de busca (`Search`) dentro de um **timeout curto** e executa ações (`Activate`) sob demanda.

```text
[Spotlight (GTK)] ──(D-Bus paralelo + timeout)──▶ [Seu Plugin] ──▶ Dados locais / API
        │                                                 ▲
        └─ lê ~/.local/share/spotlight/plugins/*.json ────┘ (exec opcional em background)
```

O Spotlight possui **hot-reload** para manifestos (via `gio::FileMonitor` e ao reabrir o painel) e **cache curto em memória** (TTL padrão de `3000 ms`, configurável por plugin).

---

## 2. Contrato Oficial (Referência Exata)

### 2.1 Interface D-Bus

- **Bus**: D-Bus **Session Bus**
- **Interface**: `org.freedesktop.Spotlight.Plugin1`
- **Object Path**: configurável em `object_path` no manifesto. Se omitido, o Spotlight deriva automaticamente do `dbus_name` (ex.: `org.exemplo.Notas` → `/org/exemplo/Notas`).

#### Método 1: `Search`

```text
Search(query: s, limit: u) -> a(a{sv})
```

- **Entrada**:
  - `query` (`s`): texto digitado pelo usuário (já sem o prefixo do modo/plugin, quando aplicável).
  - `limit` (`u`): número máximo de resultados solicitados pelo Spotlight.
- **Saída**: array de dicionários (`Vec<HashMap<String, Variant>>`). Campos aceitos por item:

| Chave | Tipo D-Bus | Obrigatório | Descrição |
| :--- | :--- | :--- | :--- |
| `id` | `s` | **Sim** | Identificador único e estável do item (não vazio, sem `\0`). |
| `title` | `s` | **Sim** | Título principal exibido na linha do Spotlight. |
| `subtitle` | `s` | Não | Subtítulo/contexto (se omitido, usa o `name` do manifesto). |
| `icon` | `s` | Não | Nome de ícone do tema GTK (ex.: `utilities-terminal`, `text-x-generic`) ou path de imagem (sem `\0`). |
| `score` | `i` / `u` / `x` | Não | Relevância sugerida pelo plugin (`0..=1000`). Se omitido, o Spotlight calcula pelo match no `title`. |
| `kind` | `s` | Não | Categoria semântica do item (`"note"`, `"page"`, `"command"`, `"task"` etc.). |
| `actions` | `a{ss}` | Não | Ações extras exibidas ao pressionar **`Tab`** no resultado (`{"chave": "Rótulo amigável"}`). |

#### Método 2: `Activate`

```text
Activate(id: s, action: s) -> b
```

- **Entrada**:
  - `id` (`s`): o mesmo `id` retornado em `Search`.
  - `action` (`s`):
    - `""` (string vazia) quando o usuário pressiona **`Enter`** diretamente no resultado (ação primária/padrão).
    - `"<chave>"` quando o usuário pressiona **`Tab`** e escolhe uma das ações de `actions (a{ss})`.
- **Saída**: `true` se a ação foi executada com sucesso (fecha o painel do Spotlight), `false` caso contrário.

---

### 2.2 Formato do Manifesto (`.json`)

Salve em `~/.local/share/spotlight/plugins/<nome>.json` (máximo 64 KiB). Se um arquivo do usuário tiver o mesmo `id` que um manifesto de sistema (`/usr/share/spotlight/plugins/`), o do usuário **sobrescreve** o do sistema.

```json
{
  "id": "org.exemplo.meuplugin",
  "name": "Meu Plugin",
  "exec": "/caminho/ou/binario-no-path",
  "dbus_name": "org.exemplo.MeuPlugin",
  "object_path": "/org/exemplo/MeuPlugin",
  "categories": ["notes"],
  "prefixes": ["mp "],
  "min_query_length": 2,
  "priority": 55,
  "timeout_ms": 250,
  "max_results": 6,
  "enabled": true,
  "autostart": false,
  "token_env": "",
  "cache_ttl_ms": 3000
}
```

| Campo | Obrigatório | Padrão | Regras e Comportamento |
| :--- | :--- | :--- | :--- |
| `id` | **Sim** | — | Identificador único (ex.: `"org.obsidian.spotlight"`). |
| `name` | **Sim** | — | Nome amigável exibido como fallback no subtítulo. |
| `dbus_name` | **Sim** | — | Bus name válido (deve conter `.`, apenas `[A-Za-z0-9_.-]`). |
| `object_path` | Não | `/<dbus_name>` | Caminho D-Bus começando com `/`. |
| `exec` | Não | `null` | Binário (+ args estáticos separados por espaço, **sem shell**). Se o plugin não estiver no bus ao buscar, o Spotlight dispara `exec` em background (cooldown de 5s entre tentativas). |
| `categories` | Não | `[]` | Plugins com `"commands"`, `"command"`, `"terminal"` ou `"shell"` recebem buscas de `!` e `>`. |
| `prefixes` | Não | `[]` | Prefixos dedicados (ex.: `["obs "]`). Quando usados, dão bônus de ranking e enviam apenas o texto após o prefixo. |
| `min_query_length` | Não | `2` | Mínimo de caracteres para disparar busca (`0..=32`). |
| `priority` | Não | `50` | Peso no ranking (`0..=100`). |
| `timeout_ms` | Não | `250` | Prazo por consulta (`50..=1500` ms). Use ~`200-300` para dados locais e ~`700-1000` para APIs HTTP. |
| `max_results` | Não | `6` | Limite `limit` enviado em `Search` (`1..=20`). |
| `enabled` | Não | `true` | Defina `false` para desativar um plugin sem apagar o arquivo. |
| `autostart` | Não | `false` | Se `true` e `exec` estiver definido, pré-inicia o plugin quando o Spotlight abre. |
| `token_env` | Não | `null` | Nome de variável de ambiente obrigatória (ex.: `"NOTION_TOKEN"`). Se ausente/vazia, o plugin é ignorado sem erros. |
| `cache_ttl_ms` | Não | `3000` | Cache em memória no Spotlight (`0..=30000` ms). Use `0` para sempre consultar ao vivo. |

---

## 3. Regras Obrigatórias para Agentes de IA

Ao gerar um plugin para o Spotlight, **siga sempre estas regras**:

1. **Nunca bloqueie `Search` nem `Activate`**:
   - Respeite o orçamento de `timeout_ms` (`< 250 ms` para local, `< 800 ms` para rede com HTTP timeout explícito).
   - Se o plugin depender de disco grande, faça leitura limitada (ex.: até 64 KiB por arquivo) ou mantenha índice leve em memória com atualização por `mtime`.
   - Em `Activate`, dispare processos externos (`xdg-open`, navegador, terminal) com `spawn()` sem esperar o término (`wait()`).
2. **Resiliência e Backoff**:
   - Após **3 falhas/timeouts seguidos**, o Spotlight coloca o plugin em cooldown progressivo (`2s` → `4s` → `8s` → `16s` → `30s`).
   - Portanto, se o arquivo/vault/token ainda não existir, retorne lista vazia `[]` rapidamente em vez de lançar erro D-Bus ou travar.
3. **Segurança**:
   - **Nunca** passe a `query` do usuário para `sh -c`, `os.system` ou `eval`.
   - Valide todo `id` recebido em `Activate(id, action)` (ex.: rejeite `..`, `/`, `\0` ou busque em uma whitelist/índice em memória).
   - Nunca registre tokens/segredos (`token_env`) em logs ou no subtítulo dos resultados.
   - Nunca inclua byte nulo `\0` em `id`, `icon` ou chaves de `actions`.
4. **Ação primária vs. `Tab`**:
   - Trate `action == ""` em `Activate` como a ação principal (ex.: abrir nota/URL/executar comando).
   - Retorne ações secundárias em `actions: a{ss}` (ex.: `{"open": "Abrir", "copy": "Copiar URL"}`) para aparecerem no menu contextual `Tab`.
5. **Convenções XDG e Portabilidade**:
   - Leia configurações/dados respeitando `XDG_CONFIG_HOME` / `XDG_DATA_HOME` antes de cair para `~/.config` / `~/.local/share`.
   - No `exec` do manifesto, prefira caminho absoluto ou binário instalado em `~/.local/bin/`, evitando depender de `cd` ou ambiente de terminal interativo.

---

## 4. Prompt Pronto para Usar com Agente de IA

Copie e cole o bloco abaixo no seu agente de IA favorito, preenchendo apenas os campos entre `[...]`:

```markdown
Quero criar um plugin nativo para o Spotlight seguindo exatamente o contrato em `docs/creating-plugins-with-ai.md`.

**Objetivo do plugin:**
[Descreva aqui o que o plugin deve buscar e o que deve fazer ao ativar]

**Detalhes:**
- Linguagem desejada: [Python (PyGObject) / Rust (zbus)]
- Fonte de dados: [ex.: arquivos Markdown em ~/Obsidian, API do Todoist via $TODOIST_TOKEN, bookmarks etc.]
- Prefixo opcional (se houver): [ex.: "todo " ou nenhum]
- Ação no Enter (`action == ""`): [ex.: abrir URL / abrir arquivo / copiar texto]
- Ações extras no Tab (`actions`): [ex.: copiar link, abrir pasta]

**Entregáveis esperados:**
1. O código executável do plugin implementando `org.freedesktop.Spotlight.Plugin1` (`Search` e `Activate`) com validação de `id`, limites de leitura/timeout e sem shell injection.
2. O manifesto `.json` pronto para `~/.local/share/spotlight/plugins/`.
3. Um teste automatizado ou script de verificação usando `dbus-run-session` + `gdbus`/`busctl` comprovando `Search` e `Activate`.
```

---

## 5. Templates Prontos (Mínimos e Testados)

### 5.1 Template Python 3 (Zero dependências `pip`, usa `PyGObject`)

Na maioria das distros Linux desktop (Fedora, Ubuntu, Debian, Arch, openSUSE), `python3-gi` (`gi.repository.Gio`/`GLib`) já vem instalado por padrão.

```python
#!/usr/bin/env python3
import os
import sys
import gi

gi.require_version("Gio", "2.0")
gi.require_version("GLib", "2.0")
from gi.repository import Gio, GLib

BUS_NAME = "org.exemplo.MeuPlugin"
OBJECT_PATH = "/org/exemplo/MeuPlugin"

XML = """
<node>
  <interface name="org.freedesktop.Spotlight.Plugin1">
    <method name="Search">
      <arg type="s" name="query" direction="in"/>
      <arg type="u" name="limit" direction="in"/>
      <arg type="a(a{sv})" name="results" direction="out"/>
    </method>
    <method name="Activate">
      <arg type="s" name="id" direction="in"/>
      <arg type="s" name="action" direction="in"/>
      <arg type="b" name="ok" direction="out"/>
    </method>
  </interface>
</node>
"""

ITEMS = [
    {"id": "doc-1", "title": "Guia de Arquitetura", "subtitle": "Notas · arquitetura.md", "target": "https://example.com/arch"},
    {"id": "doc-2", "title": "Checklist de Deploy", "subtitle": "Notas · deploy.md", "target": "https://example.com/deploy"},
]


def handle_search(query: str, limit: int):
    q = query.strip().lower()
    out = []
    for item in ITEMS:
        if len(out) >= max(1, min(limit, 20)):
            break
        title_low = item["title"].lower()
        if q and q not in title_low and q not in item["subtitle"].lower():
            continue
        score = 950 if title_low == q else (820 if title_low.startswith(q) else 650)
        out.append({
            "id": GLib.Variant("s", item["id"]),
            "title": GLib.Variant("s", item["title"]),
            "subtitle": GLib.Variant("s", item["subtitle"]),
            "icon": GLib.Variant("s", "text-x-generic"),
            "score": GLib.Variant("i", score),
            "kind": GLib.Variant("s", "note"),
            "actions": GLib.Variant("a{ss}", {
                "open": "Abrir no navegador",
                "copy": "Copiar link",
            }),
        })
    return GLib.Variant("(aa{sv})", (out,))


def handle_activate(item_id: str, action: str) -> bool:
    item = next((i for i in ITEMS if i["id"] == item_id), None)
    if not item:
        return False
    if action == "copy":
        # Exemplo simples sem shell; em produção use wl-copy / xclip / Gio
        return True
    Gio.AppInfo.launch_default_for_uri(item["target"], None)
    return True


def on_method_call(conn, sender, path, iface, method, params, invocation):
    if method == "Search":
        query, limit = params.unpack()
        invocation.return_value(handle_search(query, limit))
    elif method == "Activate":
        item_id, action = params.unpack()
        ok = handle_activate(item_id, action)
        invocation.return_value(GLib.Variant("(b)", (ok,)))
    else:
        invocation.return_dbus_error(
            "org.freedesktop.DBus.Error.UnknownMethod",
            f"Unknown method: {method}",
        )


def main():
    node_info = Gio.DBusNodeInfo.new_for_xml(XML)
    iface_info = node_info.interfaces[0]
    loop = GLib.MainLoop()

    def on_bus_acquired(conn, _name):
        conn.register_object(OBJECT_PATH, iface_info, on_method_call, None, None)

    def on_name_lost(_conn, _name):
        loop.quit()

    owner_id = Gio.bus_own_name(
        Gio.BusType.SESSION,
        BUS_NAME,
        Gio.BusNameOwnerFlags.NONE,
        on_bus_acquired,
        None,
        on_name_lost,
    )
    try:
        loop.run()
    finally:
        Gio.bus_unown_name(owner_id)


if __name__ == "__main__":
    sys.exit(main())
```

### 5.2 Template Rust (`zbus` 4)

Você pode usar [src/bin/spotlight-shell-plugin.rs](file:///home/mmlo/dev/spotlight/src/bin/spotlight-shell-plugin.rs) como referência completa em produção, ou partir deste esqueleto:

```rust
use std::collections::HashMap;
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{OwnedValue, Value};

struct MeuPlugin;

fn ov_str(s: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(s)).expect("valid string")
}

#[interface(name = "org.freedesktop.Spotlight.Plugin1")]
impl MeuPlugin {
    fn search(&self, query: &str, limit: u32) -> Vec<HashMap<String, OwnedValue>> {
        let q = query.trim().to_lowercase();
        let mut out = Vec::new();
        if q.is_empty() || limit == 0 {
            return out;
        }
        let mut actions = HashMap::new();
        actions.insert("open".to_string(), "Abrir item".to_string());

        let mut item = HashMap::new();
        item.insert("id".to_string(), ov_str("item-1"));
        item.insert("title".to_string(), ov_str(&format!("Resultado: {query}")));
        item.insert("subtitle".to_string(), ov_str("Meu Plugin"));
        item.insert("icon".to_string(), ov_str("application-x-executable"));
        item.insert("score".to_string(), OwnedValue::from(800i32));
        item.insert("kind".to_string(), ov_str("note"));
        item.insert("actions".to_string(), OwnedValue::from(actions));
        out.push(item);
        out
    }

    fn activate(&self, id: &str, action: &str) -> bool {
        if id != "item-1" {
            return false;
        }
        let _ = action; // "" = Enter (ação padrão), ou chave de `actions` (Tab)
        true
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::session()?;
    conn.object_server()
        .at("/org/exemplo/MeuPlugin", MeuPlugin)?;
    conn.request_name("org.exemplo.MeuPlugin")?;
    loop {
        std::thread::park();
    }
}
```

---

## 6. Como Testar e Depurar Antes de Abrir o Spotlight

1. **Suba seu plugin manualmente em um terminal** e verifique se ele registrou o nome no D-Bus:
   ```sh
   busctl --user list | grep org.exemplo.MeuPlugin
   ```
2. **Teste `Search` diretamente via `gdbus`**:
   ```sh
   gdbus call --session \
     --dest org.exemplo.MeuPlugin \
     --object-path /org/exemplo/MeuPlugin \
     --method org.freedesktop.Spotlight.Plugin1.Search \
     "arquitetura" 5
   ```
3. **Teste `Activate` diretamente via `gdbus`**:
   ```sh
   gdbus call --session \
     --dest org.exemplo.MeuPlugin \
     --object-path /org/exemplo/MeuPlugin \
     --method org.freedesktop.Spotlight.Plugin1.Activate \
     "doc-1" ""
   ```
4. **Instale o manifesto em `~/.local/share/spotlight/plugins/`**:
   - Garanta `chmod +x` no script/binário configurado em `"exec"`.
   - Ao abrir o Spotlight, ele recarrega os manifestos automaticamente.
   - Se o resultado tiver `actions`, selecione a linha no Spotlight e pressione **`Tab`** para listar as ações secundárias.

---

## 7. Referências de Ideias Comuns

- **Obsidian (local + conteúdo)**:
  - `categories: ["notes"]`, `prefixes: ["obs "]`, `timeout_ms: 250`.
  - Percorra arquivos `.md` com limite de profundidade e leitura limitada (ex.: 64 KiB por arquivo), dê score maior para match no título (`~900`) e menor para match no corpo (`~650` com snippet no `subtitle`), e abra via `obsidian://open?...` em `Activate`.
- **Notion (API HTTP)**:
  - `categories: ["notes", "docs"]`, `token_env: "NOTION_TOKEN"`, `timeout_ms: 800`, `cache_ttl_ms: 5000`.
  - Use timeout HTTP menor que `timeout_ms` (ex.: `650 ms`), priorize resultados por `last_edited_time` e abra a URL da página em `Activate`.
- **Shell (comandos seguros e aliases)**:
  - Veja o exemplo oficial incluído no repositório em [src/bin/spotlight-shell-plugin.rs](file:///home/mmlo/dev/spotlight/src/bin/spotlight-shell-plugin.rs), que lê `~/.local/share/spotlight/commands/*.toml` e aliases de `~/.bashrc` / `~/.zshrc`.
  - Todos os plugins descobertos também ganham toggles individuais diretamente no menu de configurações (engrenagem) do Spotlight, persistidos em `preferences.ini` (`disabled_plugins`).
