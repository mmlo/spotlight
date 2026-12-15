# Política de privacidade: Spotlight Histórico para Chromium (rascunho)

A extensão tem um único propósito: permitir a pesquisa do histórico de navegação pelo Spotlight para Linux no próprio computador do usuário. Ela só conecta um perfil após o usuário clicar em “Conectar este perfil” e conceder a permissão de histórico pelo navegador.

Quando o usuário pesquisa um domínio no Spotlight, o navegador consulta o histórico do perfil autorizado. A extensão devolve ao aplicativo local os URLs e títulos correspondentes e o horário da última visita. A API de histórico pode retornar visitas sincronizadas que já constem no perfil. A extensão não ativa sincronização, não consulta outros perfis ou contas e não funciona em janelas anônimas.

A comunicação utiliza Native Messaging do navegador e um conector instalado localmente. A extensão não envia dados de navegação para servidores, não usa publicidade ou telemetria, não comercializa ou partilha o histórico com terceiros e não salva os resultados. A preferência de conexão é armazenada localmente no perfil. O Spotlight usa os resultados temporariamente para exibir a busca; a extensão não cria um arquivo de histórico.

Para interromper o acesso, abra o ícone da extensão e clique em “Desconectar e revogar acesso”. Também é possível remover a permissão no navegador ou desinstalar a extensão. O histórico original não é apagado ou modificado por essas ações.

**Antes da publicação:** informar canal público de contato do responsável, data de vigência e link permanente da versão publicada desta política.
