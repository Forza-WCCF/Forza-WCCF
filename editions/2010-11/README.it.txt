Forza-WCCF 2010-11 (Rev D) su PC
================================
(English: README.txt - 日本語: README.ja.txt)

COS'È
  Strumenti per la vostra copia di WCCF 2010-11 (Rev D): un launcher, sostituti dell'hardware del cabinato e un
  pannello nel gioco. Il server, il proiettore (il grande schermo comune) e un cabinato giocatore (posto 1) girano su
  un solo PC Windows. Il gioco non è incluso e Forza-WCCF non contiene nessun file originale: CONFIGURA crea tutto
  dalla vostra copia. Note di versione: CHANGELOG.md (in inglese).

COSA SERVE
  - Windows 10 o 11, a 64 bit, con il gioco su un disco NTFS (di solito C: e D: lo sono).
  - La vostra copia del gioco, Rev D, come cartella di file: quella con client_Release.exe, control_Release.exe e
    match_Release.exe.
  - DirectX 9: il "DirectX End-User Runtime (June 2010)" di Microsoft. CONFIGURA avvisa se manca.

CONFIGURAZIONE (una volta sola)
  1. Estraete Forza-WCCF in una cartella tutta sua. Anche il gioco va in una cartella sua, con un percorso semplice
     come D:\Games\WCCF: il gioco non parte con lettere non inglesi nei nomi delle cartelle.
  2. Aprite Launcher.exe e scegliete la lingua in alto a destra (English, Italiano o 日本語).
  3. Trascinate la cartella del gioco su Launcher.exe, oppure aprite CONFIGURAZIONE, scegliete la cartella del gioco
     (Sfoglia, o trascinatela) e premete CONFIGURA. Controlla che sia la Rev D, fa le modifiche elencate in COSA CAMBIA
     LA CONFIGURAZIONE e crea il catalogo e le immagini delle carte (circa un minuto). CONFIGURA una seconda volta
     controlla e ripara.

LAUNCHER
  PARTITA          DOVE GIOCARE (Questo PC o Online), poi GIOCA. FERMA IL GIOCO chiude il gioco (durante una
                   partita: CLICCA ANCORA).
  CONFIGURAZIONE   cartella del gioco, CONFIGURA, ANNULLA CONFIGURAZIONE, IMMAGINI CARTE (Dal gioco, oppure
                   Pacchetto HQ con Scegli pacchetto).
  AGGIORNAMENTO    elenca le versioni pubblicate: sceglietene una, poi AGGIORNA. Il gioco viene configurato di nuovo
                   da solo; club, tasti e impostazioni in data\ restano. Una volta al giorno il Launcher cerca una
                   versione più recente e avvisa quando ce n'è una.
  DETTAGLI         cosa ha fatto il Launcher, con Copia e Salva i log.
  La lingua in alto a destra vale per il Launcher e per i testi del gioco (vedete TESTI DEL GIOCO). Il gioco la segue
  dal GIOCA successivo.

PARTITA
  GIOCA avvia in circa 30 secondi il server, la finestra del proiettore, la finestra del posto 1 con il pannello e il
  driver dei tasti. Solo il proiettore e il posto 1 mostrano una finestra.
  Audio: il proiettore parte senza audio e il posto 1 al 4% del volume del PC. Cambiateli dal Mixer volume di Windows;
  all'avvio successivo tornano come prima.
  Il gioco va a turni: una finestra di iscrizione (ENTRY), poi le partite. Forza-WCCF tiene aperta l'iscrizione per
  2 minuti. Inserite la carta club subito dopo l'avvio per giocare nel primo turno. Per cambiare il tempo, modificate
  FIX_REST_ENTRY_TIME (in secondi) in local\ctrl_user_option.conf nella cartella del gioco.
  Il vostro club è salvato in data\save\seat1_club.bin. Fatene una copia.
  La versione di Forza-WCCF è sotto l'edizione, in basso a sinistra nella finestra del posto 1, e in IMPOSTAZIONI
  sotto ADESSO. Indicatela quando segnalate un problema.

TASTI
  Prima cliccate sulla finestra del posto 1. I tasti contano solo quando una finestra del gioco è in primo piano.
      I       carta club dentro / fuori (una carta nuova crea il vostro club: licenza da allenatore, nome del club)
      Invio   START (gioco libero: non serve il gettone)
      X       conferma        C   tiro           frecce   tattiche
      F11     finestra o schermo intero
      P       mette in pausa una partita
  I pulsanti intorno all'immagine fanno lo stesso.
  TASTI elenca ogni pulsante del cabinato con una colonna TASTIERA e una colonna CONTROLLER.
    Tastiera: cliccate una casella e premete il tasto. Un tasto già usato da un altro pulsante si scambia con quello.
    Esc, F10, F11, Alt e i tasti Windows restano liberi.
    Controller: cliccate una casella, poi premete un pulsante o muovete la levetta o la croce direzionale. Funzionano un
    encoder USB collegato a veri pulsanti da cabinato, un arcade stick e un gamepad. Un encoder che scrive tasti va
    nella colonna TASTIERA.
    Il clic destro su una casella CONTROLLER la svuota.
    Le modifiche valgono subito e sono salvate in data\keys.txt. Ripristina tasti (o eliminare quel file) riporta i
    tasti qui sopra.

PANNELLO
  Intorno all'immagine del posto 1: i pulsanti del cabinato, la formazione e le pagine CARTE, TASTI, IMPOSTAZIONI,
  CARTA CLUB e PAUSA.
  Formazione: le vostre carte su un tavolo. Trascinate per spostare, lasciate su una carta per scambiarle, trascinate
  fuori dal tavolo per toglierne una.
  CARTE apre la pagina CARTE: tutte le 3.909 carte giocatore, ricerca, filtri, ordinamento, un cursore per ogni
  statistica. Un clic mette una carta sul vostro tavolo.

PAUSA
  P o PAUSA ferma una partita per al massimo 20 secondi: una pagina IN PAUSA copre l'immagine e l'audio si spegne.
  P o RIPRENDI la chiude prima. La pausa successiva aspetta 10 secondi. Il tasto si cambia in TASTI.
  Funziona solo in una partita su questo PC, senza altri posti collegati e senza proiettore acceso; altrimenti il
  pannello dice perché.

IMPOSTAZIONI
  ADESSO            collegamento al server, sessione della carta club, chiusure anomale, ultimo salvataggio, ultimo
                    backup, versione.
  PROSSIMO AVVIO    DOVE GIOCARE: Questo PC, oppure Online con l'indirizzo di un server. Salvato in data\panel.txt.
  RIAVVIA ORA       clic, poi CLICCA ANCORA: riavvia il gioco con queste scelte. Non durante una partita. Se il server
                    non cambia, si riavvia solo il vostro cabinato.
  VISTA             DISPOSIZIONE: CABINATO (pulsanti intorno al gioco) o COMPATTA (gioco più grande, senza pulsanti:
                    usate i tasti o il controller). RITARDO ANTEPRIMA CARTA (NO: nessuna carta grande quando il mouse
                    si ferma). Entrambi valgono subito.
  LOG               SALVA I LOG salva i log di questa partita come forza-wccf-logs-DATA-ORA.zip nella cartella
                    Download e mostra dove. La carta club non c'è mai, e il nome utente Windows e il nome del PC
                    vengono tolti. Mandate il file a chi ve l'ha chiesto, insieme a cosa è andato storto. Non viene
                    caricato niente.

CARTA CLUB
  Mostra la vostra carta club: club, allenatore, contratto, campionato, premi, stato della carta (sessione, chiusure
  anomale, copie salvate, backup) e la rosa (in rosso = infortunati). Si aggiorna a ogni salvataggio.
  Una carta riceve una chiusura anomala quando una partita finisce senza salvataggio, per esempio se il posto 1 viene
  chiuso durante una partita. Con 2 chiusure anomale la carta perde i diritti di scambio.
  LE TUE CARTE (più di un club)
    NUOVA CARTA CLUB    mette da parte questo club e una carta vuota nello slot. Inseritela (I) e il gioco crea un
                        nuovo club.
    GIOCA QUESTO CLUB   rimette quel club nello slot.
    Clic, poi CLICCA ANCORA. Ogni cambio riavvia il vostro cabinato (circa un minuto) e non avviene mai durante una
    partita. Nessuna carta viene mai eliminata; gli altri club sono in data\save\cards.
  Ogni club ha la sua formazione. Un club nuovo riceve un 4-4-2 con le riserve in panchina. La formazione sta accanto
  al file della carta (una cartella .board). Un tavolo che non appartiene a nessuna carta va in
  data\save\boards_unknown.
  AZZERA E RIAVVIA (sotto la carta, quando la carta ha chiusure anomale): clic, poi CLICCA ANCORA. Il gioco
  si riavvia con le chiusure anomale a 0; prima la vecchia carta va in data\save\backup. Non durante una partita.
  Diritti di scambio o soldi già persi restano persi.
  Quando un contratto finisce, inserite di nuovo la carta dopo l'ultima partita: il gioco sposta il vostro allenatore
  su una carta nuova e voi create un nuovo club. La vecchia carta resta in LE TUE CARTE come NON GIOCABILE.

USCIRE
  Dopo una partita la carta club esce da sola (o premete I). Poi chiudete la finestra del gioco (X o Alt+F4). Si ferma
  anche tutto ciò che Forza-WCCF ha avviato: il proiettore, il server, i suoi motori delle partite e i programmi di
  aiuto. data\logs\run_ended.txt elenca cosa è stato fermato. Chiudere la finestra del proiettore fa lo stesso.
  Durante una partita, chiudere il posto 1 chiude la partita senza salvataggio e dà alla carta una chiusura anomala.
  Con la carta club inserita, chiudere il posto 1 mostra prima PARTITA IN CORSO: CONTINUA A GIOCARE torna al gioco,
  ESCI ORA lo chiude. Chiudere il proiettore durante una partita lascia giocare il posto 1.
  Se una finestra del gioco si blocca e si chiude, il resto non si ferma; il proiettore continua. Il suo log
  (data\logs\run_seat1.txt o run_projector.txt) dice cosa è successo.

ONLINE
  Lobby: scegliete Online in PARTITA. In Indirizzo del server scrivete un server (HOST o HOST:PORTA). SALE elenca le
  sue sale: NOME, GIOCATORI (x/8), PING e STATO (APERTA, IN PARTITA, PIENA, CHIUSA, NESSUNA RISPOSTA), con il tempo
  alla prossima ENTRY. Filtri: Solo sale aperte, Ping sotto i 150 ms.
  Scegliete una riga e premete ENTRA per prendere un posto. Poi aprite Indirizzo del server e premete CONNETTI: il
  gioco parte su quel posto. GIOCA nella scheda PARTITA riporta solo a ONLINE. ESCI lascia il posto. Se il gioco o il
  Launcher si chiudono, Rientra (offerto per 75 secondi) riprende lo stesso posto. STANZE VS è in grigio per 2010-11.
  Tasti: Su/Giù riga, Sinistra/Destra o Tab elenco, Invio ENTRA, F5 aggiorna, Esc ESCI.
  Gamepad: croce direzionale o levetta sinistra per muoversi, A = Invio, B = Esc, X = aggiorna, LB/RB = elenco.
  Ogni PC fa girare solo il proprio cabinato. Senza la lobby: Online in PROSSIMO AVVIO nelle IMPOSTAZIONI. Per
  ospitare un server, vedete PER CHI OSPITA E PER I TESTER.
  Dopo un blocco viene tenuta un'istantanea della memoria in data\dumps (le 5 più recenti); SALVA I LOG mette le più
  recenti nello ZIP.

TESTI DEL GIOCO
  La lingua in alto a destra di Launcher.exe sceglie i testi del gioco: English, Italiano, oppure il giapponese
  originale con 日本語. Chiudete prima il gioco; il cambio vale dal GIOCA successivo.
  L'inglese copre circa 7.200 righe di testo a schermo, i nomi dei giocatori (grafia latina originale, es. M.DIARRA),
  i nomi delle abilità, i nomi delle squadre CPU, il ticker "Next match" del proiettore, le date, i soldi in dollari
  con le virgole ($3,982,700) e il nome predefinito della sala. Viene creato sul vostro PC dai vostri file di gioco, e
  ogni riga viene controllata. I file originali restano in data\english_backup.
  Restano in giapponese: i nomi di paesi e prefetture (quelli inglesi fanno bloccare il server), le aree della
  classifica di rete e le scritte dentro le immagini (loghi, titoli, le sei statistiche della squadra, OK / BACK).
  Quattro schermate rare mostrano i soldi in due pezzi ("$2 million$299000"): un evento dei tifosi, un'età dell'oro,
  una crisi finanziaria e la fine di un contratto.
  I premi salvati prima di attivare l'inglese tengono i nomi giapponesi.
  L'italiano funziona allo stesso modo. Ogni riga è l'italiano di Forza-WCCF, altrimenti l'italiano originale del
  WCCF europeo più vecchio, altrimenti l'inglese; mai il giapponese. Il font del gioco non ha lettere accentate,
  quindi sono scritte con un apostrofo (perche', citta'). I nomi dei giocatori e delle squadre CPU e i soprannomi dei
  tifosi restano in inglese.

COSA CAMBIA LA CONFIGURAZIONE   (ANNULLA CONFIGURAZIONE la toglie tutta)
  cartella del gioco   aggiunge wccfk.dll e fa usare quella ai programmi del gioco; aggiunge
                       local\client_user_option.conf (proiettore) e local\ctrl_user_option.conf (server)
  accanto              seat1\  il cabinato giocatore: collegamenti ai file della cartella del gioco, una sua copia
                               modificata di client_Release.exe, le sue impostazioni
                       misc\FlatPanelReader_Emulator\exe\FPR_Emu.exe  il programma del tavolo delle carte che il gioco
                               avvia
  Nient'altro cambia sul PC.

BUONO A SAPERSI
  - I salvataggi della carta club vanno prima in un file temporaneo, così un blocco o un calo di corrente non possono
    rovinare la carta. Prima del primo salvataggio di ogni sessione la carta viene copiata in data\save\backup
    (restano le 20 più recenti; CARTA CLUB le elenca). Per recuperarne una, chiudete il gioco e copiatela sopra
    data\save\seat1_club.bin.
  - Windows può chiedere se control_Release.exe può usare la rete. Va bene qualsiasi risposta; tutto resta su questo
    PC.
  - Gli antivirus possono segnalare programs\wccfk.dll e programs\inject.exe, che cambiano il modo in cui gira il
    gioco. SOURCE.txt porta al loro sorgente. Se Defender segnala un file, non disattivatelo: ripristinate il file
    dalla Cronologia protezione solo se viene dal download ufficiale, e segnalatelo:
    https://github.com/Forza-WCCF/Forza-WCCF/issues
  - Fate girare una sola copia di Forza-WCCF alla volta su un PC.
  - Se entrambe le immagini si bloccano mentre l'audio continua, Windows ha tolto la scheda grafica al gioco (un
    cambio dello schermo, Ctrl+Alt+Canc, una richiesta di amministratore). Chiudete la finestra del gioco (o FERMA IL
    GIOCO in Launcher.exe), poi avviate di nuovo.
  - I log sono in data\logs. L'avvio precedente è in data\logs\previous; quelli più vecchi sono compressi in
    data\logs\archive (circa 200 MB, i più vecchi vengono tolti per primi). Se una finestra del gioco si chiude da
    sola, il suo log (run_seat1.txt, run_projector.txt o run_server.txt) dice perché. Condividete quel log.
  - Se il posto 1 si chiude all'inizio di una partita, il gioco ha disegnato un testo che non sa formattare (un %
    di troppo). Il pannello mostra il testo così com'è e scrive una riga "badfmt:" in seat1\forza_panel.log.
    Condividete quella riga.
  - Il gioco disegna 30 immagini al secondo e le sincronizza con lo schermo solo quando il monitor principale va
    esattamente a 60 Hz. Ad altre frequenze il movimento può sembrare irregolare; 60 e 120 Hz sono regolari.

PER CHI OSPITA E PER I TESTER
  Da scrivere in un prompt dei comandi nella cartella di Forza-WCCF. Launcher.exe risponde lì; il prompt non lo
  aspetta ("start /wait Launcher.exe server" sì).
    Launcher.exe server          solo il server, in background; la finestra che l'ha avviato si chiude dopo
                                 30 secondi. Il PC deve permettere le porte TCP 20002 e 20030 e la porta UDP 20040;
                                 dietro un router, inoltratele.
    Launcher.exe remote ADDRESS  il posto 1 su quel server senza la lobby (per esempio Launcher.exe remote
                                 192.168.1.20). Anche chi ospita può giocare, con il proprio indirizzo (lo mostra
                                 ipconfig).
    Launcher.exe local           questo PC, con il proprio proiettore.
    Launcher.exe show            mostra anche la console del server.
    Launcher.exe debug           apre ogni finestra e tiene i log completi (quello del lettore di carte cresce di circa
                                 60 MB all'ora).
    Launcher.exe status          cosa è in esecuzione.
    Launcher.exe stop            ferma un server avviato con "Launcher.exe server".
    Launcher.exe stop force      ferma un gioco bloccato.

CARTELLE
  SOURCE.txt  il link al sorgente di ogni programma qui, al commit da cui è stato creato questo download
  programs\   i programmi di Forza-WCCF: wccfk.dll, forza_panel.dll (il pannello), inject.exe (avvia il pannello nel
              posto 1 e nel proiettore), forza-server.exe (il server), FPR_Emu.exe (programma del tavolo delle carte)
  fonts\      i font del pannello e le loro licenze (Noto Sans JP, Barlow Condensed, Hack)
  languages\  english\ e italian\: i testi inglesi e italiani del gioco (solo testo e impronte)
  data\       creata sul vostro PC: impostazioni (panel.txt), carta club (save\, con backup\ e gli altri club in
              cards\), tasti (keys.txt), log e cache\ (catalogo e immagini delle carte; ricreata se eliminata)
