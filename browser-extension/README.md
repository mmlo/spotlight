# Spotlight Histórico para Chromium

A extensão conecta um perfil normal do Chromium ao Spotlight para Linux. De forma local e sob demanda, obtém da API do navegador somente os resultados para o domínio consultado. Não faz coleta em segundo plano, não acessa conteúdo das páginas e não guarda nem envia o histórico para servidores.

## Desenvolvimento e validação

1. Na VM de desenvolvimento, inicie um Chrome/Chromium compatível (120 ou mais recente) com um perfil descartável, sem login ou sincronização.
2. Abra `chrome://extensions`, ligue **Modo do desenvolvedor**, clique em **Carregar sem compactação** e escolha esta pasta. Copie o ID que a página mostra. Sem a chave de produção, o ID de desenvolvimento pode variar conforme o caminho da pasta.
3. Registre o conector nativo para o navegador em teste usando **esse** ID, por exemplo `spotlight --register-history-extension google-chrome <id-da-extensao>`. Os seletores são `google-chrome`, `chromium`, `brave`, `microsoft-edge`, `vivaldi` e `opera`. Use pacotes nativos de Linux; Snap e Flatpak ainda não são suportados pelo conector. Recarregue a extensão se o conector ainda não estava registrado quando a carregou.
4. Clique no ícone da extensão, depois em **Conectar este perfil**. Confira a permissão de histórico e aceite apenas no perfil que você quer pesquisar.
5. Visite duas páginas do mesmo domínio sintético e uma página de outro domínio com o título contendo o primeiro. Sem fechar o navegador, consulte o primeiro domínio no Spotlight: apenas os URLs do domínio e seus subdomínios devem aparecer, com os mais recentes primeiro. Desconecte no popup e confirme que consultas futuras não usam a extensão. Teste outros navegadores separadamente.

Se o painel informar que o conector não está disponível, confirme que o aplicativo foi instalado e que o ID registrado corresponde ao da extensão. Clique em **Tentar novamente**. Não conecte dois perfis do mesmo navegador ao mesmo tempo. O conector deve recusar resultados ambíguos, e não escolher um perfil arbitrário. Para trocar de perfil, desconecte o anterior antes de conectar outro.

O Chromium pode incluir no histórico normal visitas sincronizadas por ele. A extensão não configura sincronização nem consulta outras contas. Janelas anônimas não são suportadas. A busca não fica limitada às últimas 24 horas; essa janela vale apenas para a exibição do texto relativo do Spotlight. O conector consulta um máximo de 5.000 candidatos na busca textual do Chromium, depois valida o host. O resultado pode ser parcial quando o limite for atingido. O Spotlight limita a quantidade enviada por consulta; nenhum histórico completo é transmitido.

Testes automatizados sem navegador real: `node --test browser-extension/tests/*.test.mjs`, a partir da raiz do repositório (Node 18+). Testes do browser devem usar somente os perfis fictícios na VM designada.

## Chrome Web Store

Empacote com `browser-extension/package.sh /caminho/spotlight-history-extension.zip`. O ZIP tem `manifest.json` na raiz e exclui documentação, testes, código do conector e quaisquer dados de usuário. O conector Linux é instalado separadamente; o ZIP da loja não o instala.

Antes de enviar à revisão:

- Crie o item no [Chrome Web Store Developer Dashboard](https://chrome.google.com/webstore/devconsole/). Use o **ID atribuído à extensão pela loja** ao registrar o conector nativo do Spotlight. Se o app ganhar um link direto de instalação, use esse mesmo ID no URL. **Não** use um ID de desenvolvimento em produção, nem amplie as origens permitidas. Se precisar testar com o mesmo ID antes da instalação via loja, use a chave **pública** do painel em uma cópia de desenvolvimento, seguindo a [documentação de `key`](https://developer.chrome.com/docs/extensions/reference/manifest/key).
- Envie uma captura do popup e outra do fluxo real com o Spotlight em dados sintéticos. Explique aos revisores como instalar o aplicativo Linux e registrar o conector; inclua o caminho de verificação sem conta pessoal.
- Declare propósito único: “Pesquisar, sob demanda, no histórico do perfil autorizado para mostrar links e última visita no Spotlight para Linux”. Justifique `nativeMessaging` para o conector local, `storage` para preferência de conexão, `alarms` para restabelecer a conexão autorizada, e a permissão opcional `history` para consultar URLs e horários.
- Publique a política de privacidade num endereço HTTPS estável e preencha as declarações do painel de acordo com o que a versão enviada efetivamente acessa e transmite. Não declare ausência de acesso ao histórico: ele é acessado após autorização e compartilhado com o aplicativo local. Use [PRIVACY.md](PRIVACY.md) como rascunho, não como link público final. Confira [as políticas da loja](https://developer.chrome.com/docs/webstore/program-policies/) antes da submissão.
- Depois de configurar a instalação com o ID final, repita o teste em um perfil de laboratório usando a **versão da loja** antes de divulgar a integração.

A extensão não está publicada e não inclui ID de loja, chave, credenciais ou URL fictícia de instalação.
