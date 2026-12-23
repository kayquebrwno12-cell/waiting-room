# Waiting Room

App de chamada de voz em **Rust** para **Linux e Windows**, no estilo do Grouvi: salas, voz em Opus, baixo uso de RAM (interface Slint com renderizador por software, sem GPU).

## O que tem

- **Barra de ações embaixo**, ícones no canto inferior esquerdo indo para a direita: Salas · Chamada · Perfil · Rede/VPN · Config | Mic · Fones · Sair (os três últimos só aparecem dentro de uma sala).
- **Chamada = lista de pessoas.** Cada uma tem uma moldura fina com o **banner** dela ao fundo, **avatar no canto** e o **nome ao lado**. Borda verde quando a pessoa fala. Mudo mostra o microfone cortado; surdo mostra microfone **e** fones cortados, juntos.
- **Perfil:** trocar foto, nome e banner (png/jpg/webp). Ao escolher a imagem abre um **editor de corte** (proporção fixa 1:1 para a foto, 12:1 para o banner): arraste para posicionar, role o mouse ou use o controle de zoom. Mudanças aparecem na hora para quem está na sala. Salvo em `~/.config/waiting-room` (Linux) ou `%APPDATA%\waiting-room` (Windows).
- **Busca de sala otimizada:**
  - consulta + resposta direta (a lista enche em ~20 ms, sem esperar anúncio periódico);
  - broadcast direcionado e multicast **em cada placa de rede** (o 255.255.255.255 só sai pela interface padrão no Windows);
  - atualiza sozinha enquanto a aba Salas está aberta;
  - uma sala aparece uma vez só, mesmo anunciada por LAN e VPN.
- **VPN:** funciona dentro de qualquer VPN (WireGuard, Tailscale, ZeroTier, Radmin, Hamachi, OpenVPN). Como VPN quase nunca repassa broadcast, a aba **Rede e VPN** deixa salvar IPs e faixas (`10.8.0.5`, `10.8.0.0/24`): a busca consulta esses endereços direto, e a sala também se anuncia para eles. Interfaces VPN são detectadas e a varredura cobre a sub-rede delas. O convite da sala (`IP:porta`) aparece nessa aba; quem recebe cola em "Entrar por convite ou IP".
- **Voz:** Opus 48 kHz mono, 24 kbps, 20 ms, detecção de voz (não envia silêncio), tratamento de perda de pacote. A sala é um relé UDP simples: quem cria a sala é o servidor (porta 45873 TCP+UDP; descoberta na UDP 45872). Libere essas portas no firewall do anfitrião.

## Indicador de fala e RAM

- O indicador de fala lê só uma máscara de bits atômica (sem lock, sem alocação) a cada 100 ms e mexe apenas nas linhas que mudaram. Ele **só roda com a janela em foco**: sem foco o timer é parado e os destaques são apagados; ao voltar, atualiza na hora.
- Imagens de perfil são decodificadas em RGB no tamanho em que aparecem na tela, e a sua é decodificada uma vez só.
- Build otimizado para tamanho (`opt-level = "s"`, LTO) e, no Linux/glibc, alocador com poucas arenas e imagens grandes via mmap.

## Voz e atalhos (aba Config)

- **Ativação por voz:** um medidor ao vivo com o marcador de sensibilidade em cima; o microfone abre quando a barra passa do marcador.
- **Pressionar para falar:** o microfone só abre com a tecla segurada.
- **Atalhos:** falar, mutar, desmutar, alternar mudo e alternar surdo. Aceitam combinações (ex.: Ctrl+Shift+M) ou um modificador sozinho. Clique em "Definir" e aperte a tecla; Esc cancela, × remove. Valem dentro de uma sala, mesmo com o app em segundo plano.
- Limites: só teclado (botões do mouse não). No Linux com Wayland os atalhos só funcionam com o app em foco (o sistema não deixa ler o teclado fora dele). No Windows, um jogo rodando como administrador esconde as teclas de apps comuns.

## Ruído, cores e menu por pessoa

- **Supressão de ruído** (RNNoise): liga/desliga em Config, ligada por padrão.
- **Cor do tema** em Config (5 prontas + seletor próprio). **Cor do seu indicador de fala** no Perfil; os outros veem.
- Na chamada, passe o mouse na foto de alguém e clique: **volume** (0 a 200 %) e **mutar para mim**. Vale só para você e fica salvo pelo nome da pessoa. "Perfil" ainda está desativado.

**Todos na sala precisam estar na 0.5.**

## Imagens

Foto até 256×256 e banner até 1920×160 (JPEG, qualidade alta). Na tela são redimensionados para o tamanho exato em pixels, então ficam nítidos sem pesar na RAM. Imagens escolhidas em versões antigas continuam pequenas: escolha de novo.



## Releases no GitHub

O workflow publica os binários na aba **Releases**:

- push em qualquer branch → release `latest` (pré-lançamento), substituída a cada build, com `waiting-room-linux.tar.gz` e `waiting-room-windows.zip`;
- tag `v*` (`git tag v0.4.0 && git push --tags`) → release com o nome da tag. Se você já criou essa release à mão na interface do GitHub, os binários são anexados nela.

## Compilar

Precisa de Rust (https://rustup.rs) e CMake.

**Linux (Debian/Ubuntu):**
```bash
sudo apt install build-essential cmake pkg-config libasound2-dev libopus-dev libxkbcommon-dev libfontconfig1-dev
./build.sh
```
Executável: `target/release/waiting-room`. O seletor de arquivos usa o portal do desktop (xdg-desktop-portal), presente em GNOME/KDE.

**Windows:** instale Rust (MSVC) e CMake (`winget install Kitware.CMake`), depois dê dois cliques em `build.bat`. Executável: `target\release\waiting-room.exe`.

**Sem instalar nada:** suba o projeto no GitHub; o workflow em `.github/workflows/build.yml` compila Linux e Windows e publica os executáveis como artefatos.

## Testes

`cargo test --release` — cobre protocolo/sala com dois clientes (inclui o áudio passando pelo relé UDP), Opus → mixagem, e a consulta/resposta da busca.

`cargo build --release --features demo` + variável `WR_DEMO=1` abre a interface com pessoas fictícias (útil para ver o layout). `WR_DEMO_PAGE` = call | rooms | profile | net.

## Limitações conhecidas

- A VPN é a que você já usa; o app não cria túnel próprio (isso exigiria TUN + privilégios de administrador).
- Áudio não é criptografado por si só: dentro de uma VPN o túnel já protege; em LAN aberta, não.
- Escolha de dispositivo de áudio vale a partir da próxima sala.
- Windows e Linux compilam do mesmo código, mas só o build Linux foi executado/testado durante o desenvolvimento.

## Sons

Na primeira abertura o app cria a pasta `sons` ao lado do programa (se não puder escrever ali, na pasta de configuração, em `waiting-room/sons`):
`mutar.wav`, `desmutar.wav`, `ensurdecer.wav`, `entrar.wav` (você ou alguém entra) e `sair.wav` (você ou alguém sai).
Troque por qualquer WAV com o mesmo nome (até 5 s). Apagar um arquivo silencia aquele som; apagar a pasta toda restaura os padrões.
