//src/pipeline/superscalar.rs

use std::collections::VecDeque;
use crate::pipeline::{DecodeExecuteRegister, FetchDecodeRegister, ExecuteMemoryRegister};
use crate::pipeline::parallel::{ ParallelExecutionEngine};
use crate::bytecode::instructions::Instruction;

/// Configuration pour le core superscalaire
#[derive(Debug, Clone)]
pub struct SuperscalarConfig {
    /// Nombre d'instructions à fetch par cycle
    pub fetch_width: usize,
    /// Nombre d'instructions à décoder par cycle
    pub decode_width: usize,
    /// Taille du buffer d'instructions entre decode et execute
    pub instruction_buffer_size: usize,
    /// Nombre maximum d'instructions à exécuter en parallèle
    pub execute_width: usize,
}

impl Default for SuperscalarConfig {
    fn default() -> Self {
        Self {
            fetch_width: 2,           // Fetch 2 instructions par cycle
            decode_width: 2,          // Decode 2 instructions par cycle
            instruction_buffer_size: 8, // Buffer de 8 instructions
            execute_width: 2,         // Exécute 2 instructions en parallèle
        }
    }
}

/// Buffer d'instructions entre Decode et Execute
#[derive(Debug)]
pub struct InstructionBuffer {
    /// Queue des instructions décodées prêtes pour exécution
    buffer: VecDeque<DecodeExecuteRegister>,
    /// Taille maximale du buffer
    max_size: usize,
    /// Statistiques
    pub total_entries: u64,
    pub buffer_full_stalls: u64,
}

impl InstructionBuffer {
    pub fn new(max_size: usize) -> Self {
        Self {
            buffer: VecDeque::with_capacity(max_size),
            max_size,
            total_entries: 0,
            buffer_full_stalls: 0,
        }
    }

    /// Ajoute des instructions au buffer
    pub fn push_instructions(&mut self, instructions: Vec<DecodeExecuteRegister>) -> usize {
        let mut added = 0;
        for instr in instructions {
            if self.buffer.len() < self.max_size {
                self.buffer.push_back(instr);
                self.total_entries += 1;
                added += 1;
            } else {
                self.buffer_full_stalls += 1;
                break;
            }
        }
        added
    }

    /// Retire jusqu'à `count` instructions du buffer pour exécution
    pub fn pop_instructions(&mut self, count: usize) -> Vec<DecodeExecuteRegister> {
        let mut instructions = Vec::new();
        for _ in 0..count {
            if let Some(instr) = self.buffer.pop_front() {
                instructions.push(instr);
            } else {
                break;
            }
        }
        instructions
    }

    /// Retourne le nombre d'instructions dans le buffer
    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    /// Vérifie si le buffer est plein
    pub fn is_full(&self) -> bool {
        self.buffer.len() >= self.max_size
    }

    /// Vérifie si le buffer est vide
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// Remet à zéro le buffer
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.total_entries = 0;
        self.buffer_full_stalls = 0;
    }
}

/// Core superscalaire pour PunkVM
pub struct SuperscalarCore {
    /// Configuration
    config: SuperscalarConfig,
    
    /// Buffer d'instructions entre decode et execute
    pub instruction_buffer: InstructionBuffer,
    
    /// Moteur d'exécution parallèle
    pub parallel_engine: ParallelExecutionEngine,
    
    /// Statistiques de performance
    pub stats: SuperscalarStats,
}

/// Statistiques du core superscalaire
#[derive(Debug, Clone, Default)]
pub struct SuperscalarStats {
    /// Cycles totaux
    pub total_cycles: u64,
    /// Instructions fetchées
    pub instructions_fetched: u64,
    /// Instructions décodées
    pub instructions_decoded: u64,
    /// Instructions exécutées
    pub instructions_executed: u64,
    
    /// Performance multi-instructions
    pub multi_fetch_cycles: u64,
    pub multi_decode_cycles: u64,
    pub multi_execute_cycles: u64,
    
    /// Utilisation du buffer
    pub buffer_utilization: f64,
    pub buffer_full_stalls: u64,
    
    /// IPC superscalaire
    pub superscalar_ipc: f64,
}

impl SuperscalarCore {
    pub fn new(config: SuperscalarConfig) -> Self {
        let instruction_buffer = InstructionBuffer::new(config.instruction_buffer_size);
        let parallel_engine = ParallelExecutionEngine::new();
        
        Self {
            config,
            instruction_buffer,
            parallel_engine,
            stats: SuperscalarStats::default(),
        }
    }

    /// Fetch multiple instructions par cycle
    pub fn fetch_multiple(
        &mut self,
        pc: u32,
        instructions: &[Instruction],
        fetch_stage: &mut crate::pipeline::fetch::FetchStage,
    ) -> Result<Vec<FetchDecodeRegister>, String> {
        let mut fetched_instructions = Vec::new();
        let mut current_pc = pc;
        
        for _ in 0..self.config.fetch_width {
            // Tenter de fetch une instruction
            match fetch_stage.process_direct(current_pc, instructions) {
                Ok(fd_reg) => {
                    let instruction_size = fd_reg.instruction.total_size() as u32;
                    current_pc = current_pc.wrapping_add(instruction_size);
                    fetched_instructions.push(fd_reg);
                }
                Err(_) => {
                    // Erreur de fetch, arrêter le fetch multiple
                    break;
                }
            }
        }
        
        self.stats.instructions_fetched += fetched_instructions.len() as u64;
        if fetched_instructions.len() > 1 {
            self.stats.multi_fetch_cycles += 1;
        }
        
        Ok(fetched_instructions)
    }

    /// Decode multiple instructions par cycle
    pub fn decode_multiple(
        &mut self,
        fd_regs: Vec<FetchDecodeRegister>,
        decode_stage: &mut crate::pipeline::decode::DecodeStage,
        registers: &[u64],
    ) -> Result<Vec<DecodeExecuteRegister>, String> {
        let mut decoded_instructions = Vec::new();
        let decode_count = std::cmp::min(fd_regs.len(), self.config.decode_width);
        
        for fd_reg in fd_regs.into_iter().take(decode_count) {
            match decode_stage.process_direct(&fd_reg, registers) {
                Ok(de_reg) => {
                    decoded_instructions.push(de_reg);
                }
                Err(e) => {
                    // En cas d'erreur de décodage, arrêter le traitement
                    return Err(format!("Erreur décodage: {}", e));
                }
            }
        }
        
        self.stats.instructions_decoded += decoded_instructions.len() as u64;
        if decoded_instructions.len() > 1 {
            self.stats.multi_decode_cycles += 1;
        }
        
        Ok(decoded_instructions)
    }

    /// Execute multiple instructions en parallèle
    pub fn execute_multiple(
        &mut self,
        registers: &[u64],
        sp: u64,
    ) -> Result<Vec<ExecuteMemoryRegister>, String> {
        // Retirer des instructions du buffer pour exécution
        let instructions_to_execute = self.instruction_buffer.pop_instructions(self.config.execute_width);
        
        if instructions_to_execute.is_empty() {
            return Ok(Vec::new());
        }

        println!("SUPERSCALAR: Processing {} instructions from buffer", instructions_to_execute.len());
        
        // Ajouter les instructions dans les queues appropriées
        for instruction in &instructions_to_execute {
            let (exec_unit, priority) = ParallelExecutionEngine::analyze_instruction(instruction);
            self.parallel_engine.enqueue_instruction(instruction.clone(), exec_unit, priority)?;
        }
        
        // Mettre à jour l'état ready des instructions
        self.parallel_engine.update_ready_status();
        
        // Exécuter les instructions prêtes
        let results = self.parallel_engine.execute_ready_instructions(registers, sp);
        
        self.stats.instructions_executed += results.len() as u64;
        if results.len() > 1 {
            self.stats.multi_execute_cycles += 1;
            println!("[[SUPERSCALAR EXECUTION: {} instructions exécutées en parallèle!]]", results.len());
        }
        
        // Mettre à jour les statistiques
        self.update_stats();
        
        Ok(results)
    }
    
    /// Ajoute une instruction décodée au buffer et exécute si possible
    pub fn add_and_execute(
        &mut self,
        decoded_instruction: DecodeExecuteRegister,
        registers: &[u64],
        sp: u64,
    ) -> Result<Vec<ExecuteMemoryRegister>, String> {
        // Incrémenter le compteur de cycles
        self.stats.total_cycles += 1;
        
        // Ajouter l'instruction au buffer
        let added = self.instruction_buffer.push_instructions(vec![decoded_instruction]);
        if added == 0 {
            self.stats.buffer_full_stalls += 1;
        }
        self.stats.instructions_decoded += added as u64;
        
        // Avancer le cycle du moteur parallèle
        self.parallel_engine.advance_cycle();
        
        // Tenter d'exécuter des instructions du buffer
        self.execute_multiple(registers, sp)
    }

    /// Traite un cycle superscalaire complet
    pub fn process_superscalar_cycle(
        &mut self,
        pc: u32,
        registers: &[u64],
        sp: u64,
        fetch_stage: &mut crate::pipeline::fetch::FetchStage,
        decode_stage: &mut crate::pipeline::decode::DecodeStage,
        instructions: &[Instruction],
    ) -> Result<(Vec<ExecuteMemoryRegister>, u32), String> {
        self.stats.total_cycles += 1;
        
        // Phase 1: Fetch multiple instructions
        let fetched = self.fetch_multiple(pc, instructions, fetch_stage)?;
        let next_pc = if let Some(last_instr) = fetched.last() {
            last_instr.pc + last_instr.instruction.total_size() as u32
        } else {
            pc
        };
        
        // Phase 2: Decode multiple instructions  
        let decoded = self.decode_multiple(fetched, decode_stage, registers)?;
        
        // Phase 3: Ajouter au buffer d'instructions
        let added = self.instruction_buffer.push_instructions(decoded);
        if added == 0 && !self.instruction_buffer.is_empty() {
            self.stats.buffer_full_stalls += 1;
        }
        
        // Phase 4: Execute multiple instructions
        let executed = self.execute_multiple(registers, sp)?;
        
        // Mettre à jour les statistiques
        self.update_stats();
        
        Ok((executed, next_pc))
    }

    /// Met à jour les statistiques de performance
    fn update_stats(&mut self) {
        // Calcul de l'IPC superscalaire
        if self.stats.total_cycles > 0 {
            self.stats.superscalar_ipc = self.stats.instructions_executed as f64 / self.stats.total_cycles as f64;
        }
        
        // Utilisation du buffer
        self.stats.buffer_utilization = self.instruction_buffer.len() as f64 / self.instruction_buffer.max_size as f64;
        self.stats.buffer_full_stalls = self.instruction_buffer.buffer_full_stalls;
    }

    /// Obtient les statistiques du moteur parallèle
    pub fn get_parallel_stats(&self) -> &crate::pipeline::parallel::ParallelExecutionStats {
        self.parallel_engine.get_stats()
    }

    /// Remet à zéro le core
    pub fn reset(&mut self) {
        self.instruction_buffer.reset();
        self.parallel_engine.reset();
        self.stats = SuperscalarStats::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::instructions::{Instruction, SizeType};
    use crate::bytecode::format::{InstructionFormat, ArgType};
    use crate::bytecode::opcodes::Opcode;
    use crate::pipeline::{DecodeExecuteRegister, FetchDecodeRegister};
    use crate::pipeline::fetch::FetchStage;
    use crate::pipeline::decode::DecodeStage;

    /// Crée une instruction de test
    fn create_test_instruction(opcode: Opcode, args: Vec<u8>) -> Instruction {
        Instruction {
            opcode,
            format: InstructionFormat {
                arg1_type: ArgType::Register,
                arg2_type: ArgType::Immediate8,
                arg3_type: ArgType::None,
            },
            size_type: SizeType::Compact,
            args,
        }
    }

    /// Crée un FetchDecodeRegister de test
    fn create_fetch_decode_register(opcode: Opcode, pc: u32, args: Vec<u8>) -> FetchDecodeRegister {
        FetchDecodeRegister {
            instruction: create_test_instruction(opcode, args),
            pc,
        }
    }

    /// Crée un DecodeExecuteRegister de test
    fn create_decode_execute_register(
        opcode: Opcode, 
        pc: u32, 
        args: Vec<u8>,
        rs1_value: u64,
        rs2_value: u64
    ) -> DecodeExecuteRegister {
        DecodeExecuteRegister {
            instruction: create_test_instruction(opcode, args),
            pc,
            rs1: Some(0),
            rs2: Some(1),
            rd: Some(0),
            rs1_value,
            rs2_value,
            immediate: Some(42),
            branch_addr: None,
            mem_addr: None,
            branch_prediction: None,
            stack_operation: None,
            stack_value: None,
        }
    }

    #[test]
    fn test_superscalar_config_default() {
        let config = SuperscalarConfig::default();
        assert_eq!(config.fetch_width, 2);
        assert_eq!(config.decode_width, 2);
        assert_eq!(config.execute_width, 2);
        assert_eq!(config.instruction_buffer_size, 8);
    }

    #[test]
    fn test_instruction_buffer_creation() {
        let buffer = InstructionBuffer::new(4);
        assert_eq!(buffer.len(), 0);
        assert!(buffer.is_empty());
        assert!(!buffer.is_full());
        assert_eq!(buffer.max_size, 4);
    }

    #[test]
    fn test_instruction_buffer_push_pop() {
        let mut buffer = InstructionBuffer::new(2);
        
        // Test push
        let instr1 = create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0);
        let instr2 = create_decode_execute_register(Opcode::Add, 6, vec![2, 1, 0], 10, 5);
        let instr3 = create_decode_execute_register(Opcode::Sub, 12, vec![3, 2, 1], 15, 3);
        
        let added = buffer.push_instructions(vec![instr1.clone(), instr2.clone()]);
        assert_eq!(added, 2);
        assert_eq!(buffer.len(), 2);
        assert!(buffer.is_full());
        
        // Test overflow
        let added = buffer.push_instructions(vec![instr3]);
        assert_eq!(added, 0); // Buffer plein
        assert_eq!(buffer.buffer_full_stalls, 1);
        
        // Test pop
        let popped = buffer.pop_instructions(1);
        assert_eq!(popped.len(), 1);
        assert_eq!(popped[0].instruction.opcode, Opcode::Mov);
        assert_eq!(buffer.len(), 1);
        assert!(!buffer.is_full());
        
        let popped = buffer.pop_instructions(2);
        assert_eq!(popped.len(), 1); // Un seul restant
        assert_eq!(popped[0].instruction.opcode, Opcode::Add);
        assert!(buffer.is_empty());
    }

    #[test]
    fn test_instruction_buffer_reset() {
        let mut buffer = InstructionBuffer::new(4);
        let instr = create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0);
        
        buffer.push_instructions(vec![instr]);
        assert_eq!(buffer.len(), 1);
        assert_eq!(buffer.total_entries, 1);
        
        buffer.reset();
        assert_eq!(buffer.len(), 0);
        assert_eq!(buffer.total_entries, 0);
        assert_eq!(buffer.buffer_full_stalls, 0);
    }

    #[test]
    fn test_superscalar_core_creation() {
        let config = SuperscalarConfig::default();
        let core = SuperscalarCore::new(config);
        
        assert_eq!(core.config.fetch_width, 2);
        assert_eq!(core.instruction_buffer.len(), 0);
        assert_eq!(core.stats.total_cycles, 0);
        assert_eq!(core.stats.instructions_executed, 0);
    }

    #[test]
    fn test_superscalar_stats_calculation() {
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        
        // Simuler quelques cycles et instructions
        core.stats.total_cycles = 10;
        core.stats.instructions_executed = 15;
        core.stats.multi_execute_cycles = 3;
        
        core.update_stats();
        
        assert_eq!(core.stats.superscalar_ipc, 1.5); // 15/10
        assert_eq!(core.stats.multi_execute_cycles, 3);
    }

    #[test]
    fn test_fetch_multiple_instructions() {
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        let mut fetch_stage = FetchStage::new(8);
        
        // Créer des instructions de test
        let instructions = vec![
            create_test_instruction(Opcode::Mov, vec![1, 42]),
            create_test_instruction(Opcode::Add, vec![2, 1, 0]),
            create_test_instruction(Opcode::Sub, vec![3, 2, 1]),
        ];
        
        // Test fetch multiple
        let result = core.fetch_multiple(0, &instructions, &mut fetch_stage);
        assert!(result.is_ok());
        
        let fetched = result.unwrap();
        // Devrait fetcher au maximum fetch_width instructions
        assert!(fetched.len() <= core.config.fetch_width);
        assert!(fetched.len() > 0);
        
        // Vérifier que les statistiques sont mises à jour
        assert!(core.stats.instructions_fetched > 0);
        if fetched.len() > 1 {
            assert!(core.stats.multi_fetch_cycles > 0);
        }
    }

    #[test]
    fn test_decode_multiple_instructions() {
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        let mut decode_stage = DecodeStage::new();
        
        // Créer des registres de test
        let registers = vec![0u64; 19];
        
        // Créer des FetchDecodeRegister
        let fd_regs = vec![
            create_fetch_decode_register(Opcode::Mov, 0, vec![1, 42]),
            create_fetch_decode_register(Opcode::Add, 6, vec![2, 1, 0]),
        ];
        
        let result = core.decode_multiple(fd_regs, &mut decode_stage, &registers);
        assert!(result.is_ok());
        
        let decoded = result.unwrap();
        assert!(decoded.len() <= core.config.decode_width);
        assert!(decoded.len() > 0);
        
        // Vérifier les statistiques
        assert!(core.stats.instructions_decoded > 0);
        if decoded.len() > 1 {
            assert!(core.stats.multi_decode_cycles > 0);
        }
    }

    #[test]
    fn test_execute_multiple_empty_buffer() {
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        let registers = vec![0u64; 19];
        let sp = 0x1000;
        
        // Buffer vide
        let result = core.execute_multiple(&registers, sp);
        assert!(result.is_ok());
        
        let executed = result.unwrap();
        assert_eq!(executed.len(), 0);
    }

    #[test]
    fn test_execute_multiple_with_instructions() {
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        let registers = vec![0u64; 19];
        let sp = 0x1000;
        
        // Ajouter des instructions au buffer
        let instructions = vec![
            create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0),
            create_decode_execute_register(Opcode::Add, 6, vec![2, 1, 0], 10, 5),
        ];
        
        core.instruction_buffer.push_instructions(instructions);
        assert_eq!(core.instruction_buffer.len(), 2);
        
        let result = core.execute_multiple(&registers, sp);
        assert!(result.is_ok());
        
        // Le buffer devrait être vidé après exécution
        assert!(core.instruction_buffer.len() < 2);
        
        // Vérifier les statistiques
        assert!(core.stats.instructions_executed > 0);
    }

    #[test]
    fn test_superscalar_reset() {
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        
        // Ajouter des données de test
        let instr = create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0);
        core.instruction_buffer.push_instructions(vec![instr]);
        core.stats.total_cycles = 10;
        core.stats.instructions_executed = 5;
        
        assert_eq!(core.instruction_buffer.len(), 1);
        assert_eq!(core.stats.total_cycles, 10);
        
        core.reset();
        
        assert_eq!(core.instruction_buffer.len(), 0);
        assert_eq!(core.stats.total_cycles, 0);
        assert_eq!(core.stats.instructions_executed, 0);
    }

    #[test]
    fn test_buffer_utilization_calculation() {
        let config = SuperscalarConfig {
            fetch_width: 2,
            decode_width: 2,
            execute_width: 2,
            instruction_buffer_size: 4,
        };
        let mut core = SuperscalarCore::new(config);
        
        // Buffer vide
        core.update_stats();
        assert_eq!(core.stats.buffer_utilization, 0.0);
        
        // Buffer à moitié plein
        let instructions = vec![
            create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0),
            create_decode_execute_register(Opcode::Add, 6, vec![2, 1, 0], 10, 5),
        ];
        core.instruction_buffer.push_instructions(instructions);
        
        core.update_stats();
        assert_eq!(core.stats.buffer_utilization, 0.5); // 2/4
        
        // Buffer plein
        let more_instructions = vec![
            create_decode_execute_register(Opcode::Sub, 12, vec![3, 2, 1], 15, 3),
            create_decode_execute_register(Opcode::Mul, 18, vec![4, 3, 2], 20, 8),
        ];
        core.instruction_buffer.push_instructions(more_instructions);
        
        core.update_stats();
        assert_eq!(core.stats.buffer_utilization, 1.0); // 4/4
    }

    #[test]
    fn test_ipc_calculation() {
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        
        // Test IPC = 1.0
        core.stats.total_cycles = 10;
        core.stats.instructions_executed = 10;
        core.update_stats();
        assert_eq!(core.stats.superscalar_ipc, 1.0);
        
        // Test IPC > 1.0 (superscalaire efficace)
        core.stats.instructions_executed = 15;
        core.update_stats();
        assert_eq!(core.stats.superscalar_ipc, 1.5);
        
        // Test IPC < 1.0 (sous-optimal)
        core.stats.instructions_executed = 8;
        core.update_stats();
        assert_eq!(core.stats.superscalar_ipc, 0.8);
        
        // Test division par zéro
        core.stats.total_cycles = 0;
        core.update_stats();
        assert_eq!(core.stats.superscalar_ipc, 0.0); // Devrait gérer la division par zéro
    }

    #[test]
    fn test_buffer_stalls_tracking() {
        let config = SuperscalarConfig {
            fetch_width: 2,
            decode_width: 2,
            execute_width: 2,
            instruction_buffer_size: 2, // Buffer très petit pour forcer des stalls
        };
        let mut core = SuperscalarCore::new(config);
        
        // Remplir le buffer
        let instructions = vec![
            create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0),
            create_decode_execute_register(Opcode::Add, 6, vec![2, 1, 0], 10, 5),
        ];
        let added = core.instruction_buffer.push_instructions(instructions);
        assert_eq!(added, 2);
        assert!(core.instruction_buffer.is_full());
        
        // Tenter d'ajouter plus d'instructions (devrait causer stall)
        let more_instructions = vec![
            create_decode_execute_register(Opcode::Sub, 12, vec![3, 2, 1], 15, 3),
        ];
        let added = core.instruction_buffer.push_instructions(more_instructions);
        assert_eq!(added, 0);
        assert_eq!(core.instruction_buffer.buffer_full_stalls, 1);
        
        core.update_stats();
        assert_eq!(core.stats.buffer_full_stalls, 1);
    }

    #[test]
    fn test_dependency_check_issue() {
        // Test qui reproduit le problème identifié dans l'analyse
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        let registers = vec![0u64; 19];
        let sp = 0x1000;
        
        // Ajouter des instructions simples SANS dépendances pour déboguer
        let instructions = vec![
            create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0),  // R1 = 42 (pas de dépendance)
            create_decode_execute_register(Opcode::Mov, 6, vec![2, 24], 0, 0),  // R2 = 24 (pas de dépendance)
        ];
        
        core.instruction_buffer.push_instructions(instructions);
        assert_eq!(core.instruction_buffer.len(), 2);
        
        // Débogage : vérifier l'état du parallel engine avant exécution
        println!("Instructions dans buffer: {}", core.instruction_buffer.len());
        let (alu_len, agu_len, simd_len) = core.parallel_engine.debug_queue_lengths();
        println!("Queues avant - ALU: {}, AGU: {}, SIMD: {}", alu_len, agu_len, simd_len);
        
        let result = core.execute_multiple(&registers, sp);
        assert!(result.is_ok());
        
        let executed = result.unwrap();
        println!("Instructions exécutées (cycle 1): {}", executed.len());
        println!("Instructions restantes dans buffer: {}", core.instruction_buffer.len());
        let (alu_len, agu_len, simd_len) = core.parallel_engine.debug_queue_lengths();
        println!("Queues après - ALU: {}, AGU: {}, SIMD: {}", alu_len, agu_len, simd_len);
        
        // Les résultats sont en attente, advance d'un cycle pour les récupérer
        core.parallel_engine.advance_cycle();
        // Appeler directement execute_ready_instructions pour récupérer les résultats en attente
        let executed2 = core.parallel_engine.execute_ready_instructions(&registers, sp);
        println!("Instructions exécutées (cycle 2): {}", executed2.len());
        
        // Maintenant nous devrions avoir des résultats (soit cycle 1 soit cycle 2)
        let total_executed = executed.len() + executed2.len();
        assert!(total_executed > 0, "Au moins une instruction devrait être exécutée sur 2 cycles");
    }

    #[test]
    fn test_debug_instruction_ready_status() {
        // Test pour déboguer pourquoi les instructions ne sont pas marquées comme ready
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        let registers = vec![0u64; 19];
        let sp = 0x1000;
        
        // Instruction très simple
        let instruction = create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0);
        
        // Ajouter manuellement à l'engine
        let (exec_unit, priority) = ParallelExecutionEngine::analyze_instruction(&instruction);
        println!("Instruction analysée - Unit: {:?}, Priority: {:?}", exec_unit, priority);
        
        let enqueue_result = core.parallel_engine.enqueue_instruction(instruction, exec_unit, priority);
        assert!(enqueue_result.is_ok());
        
        let (alu_len, agu_len, simd_len) = core.parallel_engine.debug_queue_lengths();
        println!("Queues après enqueue - ALU: {}, AGU: {}, SIMD: {}", alu_len, agu_len, simd_len);
        
        // Mettre à jour le statut ready
        core.parallel_engine.update_ready_status();
        
        // Vérifier si des instructions sont prêtes
        let (alu_ready, agu_ready, simd_ready) = core.parallel_engine.debug_ready_count();
        println!("Instructions ready - ALU: {}, AGU: {}, SIMD: {}", alu_ready, agu_ready, simd_ready);
        
        // Cette instruction MOV simple devrait être prête
        if alu_ready == 0 {
            println!("DÉBOGAGE: Aucune instruction ALU ready, vérifions pourquoi...");
            // Ajouter debug pour voir les dépendances
        }
        assert!(alu_ready > 0, "L'instruction MOV simple devrait être prête");
    }

    #[test]
    fn test_multi_cycle_execution() {
        let config = SuperscalarConfig::default();
        let mut core = SuperscalarCore::new(config);
        let registers = vec![0u64; 19];
        let sp = 0x1000;
        
        // Premier cycle - ajouter des instructions
        let instructions = vec![
            create_decode_execute_register(Opcode::Mov, 0, vec![1, 42], 0, 0),
            create_decode_execute_register(Opcode::Mov, 6, vec![2, 24], 0, 0),
        ];
        core.instruction_buffer.push_instructions(instructions);
        
        // Exécuter premier cycle
        let result1 = core.execute_multiple(&registers, sp);
        assert!(result1.is_ok());
        
        // Deuxième cycle - ajouter plus d'instructions
        let more_instructions = vec![
            create_decode_execute_register(Opcode::Add, 12, vec![3, 1, 2], 42, 24),
        ];
        core.instruction_buffer.push_instructions(more_instructions);
        
        // Exécuter deuxième cycle
        let result2 = core.execute_multiple(&registers, sp);
        assert!(result2.is_ok());
        
        // Vérifier que les statistiques reflètent les multiples cycles
        assert!(core.stats.instructions_executed > 0);
    }
}